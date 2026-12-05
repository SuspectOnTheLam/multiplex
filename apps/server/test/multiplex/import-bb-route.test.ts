import Database from "better-sqlite3";
import { mkdtempSync, realpathSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, expect, it, vi } from "vitest";
import { withTestHarness } from "../helpers/test-app.js";

const scratchDirs: string[] = [];

afterEach(() => {
  vi.unstubAllEnvs();
  for (const dir of scratchDirs.splice(0)) {
    rmSync(dir, { force: true, recursive: true });
  }
});

function createBbDataDir(): string {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "mx-import-bb-route-")));
  scratchDirs.push(root);
  const db = new Database(join(root, "bb.db"));
  db.exec("CREATE TABLE marker (label TEXT)");
  db.close();
  return root;
}

it("serves the Import from bb contract under /api/v1/multiplex/import-bb", async () => {
  const sourceDir = createBbDataDir();
  vi.stubEnv("BB_IMPORT_SOURCE_DIR", sourceDir);
  await withTestHarness(async ({ app }) => {
    const before = await app.request("/api/v1/multiplex/import-bb");
    expect(before.status).toBe(200);
    expect(await before.json()).toMatchObject({
      available: true,
      bbDataDir: sourceDir,
      alreadyImported: false,
    });

    const staged = await app.request("/api/v1/multiplex/import-bb", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({}),
    });
    expect(staged.status).toBe(200);
    expect(await staged.json()).toMatchObject({
      ok: true,
      copied: ["bb.db"],
      restartRequired: true,
    });

    const again = await app.request("/api/v1/multiplex/import-bb", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ overwrite: false }),
    });
    expect(await again.json()).toMatchObject({ ok: false });

    const after = await app.request("/api/v1/multiplex/import-bb");
    expect(await after.json()).toMatchObject({
      alreadyImported: true,
      pendingRestart: true,
    });

    const invalid = await app.request("/api/v1/multiplex/import-bb", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ overwrite: "yes" }),
    });
    expect(invalid.status).toBe(400);
  });
});
