import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import Database from "better-sqlite3";
import { afterEach, describe, expect, it } from "vitest";
import {
  createConnection,
  forgetServerIdInDatabaseFile,
  getOrCreateServerId,
} from "../../src/index.js";
import { createMigratedConnection } from "../../src/testing.js";

const scratchDirs: string[] = [];

afterEach(() => {
  for (const dir of scratchDirs.splice(0)) {
    rmSync(dir, { force: true, recursive: true });
  }
});

function scratchDatabasePath(): string {
  const dir = mkdtempSync(join(tmpdir(), "bb-server-id-"));
  scratchDirs.push(dir);
  return join(dir, "bb.db");
}

describe("forgetServerIdInDatabaseFile", () => {
  it("makes an imported database mint a fresh server id and keeps other settings", () => {
    const databasePath = scratchDatabasePath();
    const template = createMigratedConnection();
    template.$client.exec(
      "INSERT INTO app_settings_values (key, value, updated_at) VALUES ('requireSignIn', 'true', 1)",
    );
    const importedServerId = getOrCreateServerId(template);
    template.$client.exec(`VACUUM INTO '${databasePath.replaceAll("'", "''")}'`);
    template.$client.close();

    expect(forgetServerIdInDatabaseFile(databasePath)).toBe(true);

    const db = createConnection(databasePath);
    try {
      const freshServerId = getOrCreateServerId(db);
      expect(freshServerId).toMatch(/^srv_[0-9a-f]{32}$/u);
      expect(freshServerId).not.toBe(importedServerId);
      expect(getOrCreateServerId(db)).toBe(freshServerId);
      expect(
        db.$client
          .prepare("SELECT value FROM app_settings_values WHERE key = ?")
          .get("requireSignIn"),
      ).toEqual({ value: "true" });
    } finally {
      db.$client.close();
    }
  });

  it("leaves a database without a server id or settings table alone", () => {
    const databasePath = scratchDatabasePath();
    const sqlite = new Database(databasePath);
    sqlite.exec("CREATE TABLE marker (label TEXT NOT NULL)");
    sqlite.close();

    expect(forgetServerIdInDatabaseFile(databasePath)).toBe(false);

    const migratedPath = scratchDatabasePath();
    const template = createMigratedConnection();
    template.$client.exec(`VACUUM INTO '${migratedPath.replaceAll("'", "''")}'`);
    template.$client.close();
    expect(forgetServerIdInDatabaseFile(migratedPath)).toBe(false);
  });
});
