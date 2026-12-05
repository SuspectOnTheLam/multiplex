// Import from bb: copy a stock bb data dir (`~/.bb`) into the Multiplex data
// dir. The source is only ever read.
//
// How it works, and why:
//
// 1. Stage (POST /api/v1/multiplex/import-bb, while Multiplex runs). The bb
//    server-owned files (bb's own server-move inventory: bb.db, config.json,
//    env.json, auth-secret, machine-environment-key, AGENTS.md, attachments/,
//    skills/, theme/, plugins/npm|cache, plugins/<id>/{data.db,secrets,files,…})
//    are copied into `<dataDir>/import-bb/pending/files/`, plus a server
//    archive manifest. SQLite never opens a source database (even a
//    read-only connection writes read marks to its -shm): the main file and
//    its -wal/-journal are copied together during a quiet window, and the
//    private copy is opened and backed up into a single-file snapshot (see
//    snapshotSqliteDatabase), so nothing in the bb dir is written.
// 2. Apply (next Multiplex start, before the database opens). The running
//    server keeps its database open and holds state in memory, so the live
//    bb.db is never swapped under it. At boot the current Multiplex bb.db is
//    moved to `<dataDir>/import-bb/replaced-<time>/`, the staged files are
//    installed with bb's own server-import code (journaled, rolled back on
//    failure; anything it replaces is kept in the same replaced folder), and
//    a manual server-import marker plus a connect hold are written. The rest
//    of boot is bb's server-import path: plugin paths are re-rooted from
//    ~/.bb to the Multiplex data dir and bb's machine is swapped for this
//    one. The connect hold keeps the connect / account plugins off, so Multiplex
//    never uses the credentials of the bb that still runs from ~/.bb.
//
// Not imported: telemetry ids/outbox (another product's anonymous id),
// plugins/runtime (rebuilt on load) and plugins/snapshots (pre-update
// rollback copies). Machine-local settings that would collide with the bb
// still installed (ports, URLs, data dir) are dropped from config/env.

import Database from "better-sqlite3";
import { createHash, randomBytes } from "node:crypto";
import { createReadStream } from "node:fs";
import {
  copyFile,
  lstat,
  mkdir,
  open,
  readFile,
  readdir,
  rename,
  rm,
  stat,
  statfs,
  writeFile,
} from "node:fs/promises";
import { homedir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { constants as fsConstants } from "node:fs";
import { BRAND } from "@bb/config/brand";
import { forgetServerIdInDatabaseFile } from "@bb/db";
import { HOST_DAEMON_PROTOCOL_VERSION } from "@bb/host-daemon-contract";
import {
  installImportedServerFiles,
  listServerOwnedEntries,
  readServerImportFile,
  readServerImportJournalStatus,
  removeServerConnectHoldFile,
  removeServerImportJournalFile,
  rollBackServerImport,
  SERVER_ARCHIVE_VERSION,
  SERVER_IMPORT_BACKUP_DIR_NAME,
  serverArchiveManifestSchema,
  writeServerConnectHoldFile,
  writeServerImportFile,
  type ServerArchiveManifest,
} from "@bb/server-archive";
import type {
  MultiplexImportBbResult,
  MultiplexImportBbStatus,
} from "@bb/server-contract";
import type { ServerLogger } from "../../types.js";

export const IMPORT_BB_SOURCE_DIR_ENV = "BB_IMPORT_SOURCE_DIR";
export const IMPORT_BB_DIR_NAME = "import-bb";
const PENDING_DIR_NAME = "pending";
const IMPORTED_MARKER_FILE_NAME = "imported.json";
const LAST_ERROR_FILE_NAME = "last-error.json";
const MANIFEST_FILE_NAME = "manifest.json";
// Must match @bb/server-archive's SERVER_ARCHIVE_FILES_DIR_NAME: the staging
// layout is the one installImportedServerFiles reads.
const STAGED_FILES_DIR_NAME = "files";
const SERVER_ARCHIVE_FORMAT = "bb-server-archive";
const SERVER_DATABASE_PATH = "bb.db";
const HOST_ID_FILE_NAME = "host-id";
const SQLITE_SIDECAR_SUFFIXES = ["-wal", "-shm", "-journal"] as const;
const SQLITE_WRITER_SIDECAR_SUFFIXES = ["-wal", "-journal"] as const;
const SNAPSHOT_COPY_ATTEMPTS = 40;
const SNAPSHOT_COPY_RETRY_DELAY_MS = 250;
const SQLITE_HEADER = "SQLite format 3\0";
const FREE_SPACE_HEADROOM = 1.1;
const OVERWRITE_HINT = `choose overwrite (\`${BRAND.cliName} import-bb --overwrite\`)`;

const SKIPPED_ROOTS: readonly string[] = [
  "telemetry-id",
  "telemetry-id-v2",
  "telemetry-outbox.json",
  "plugins/runtime",
  "plugins/snapshots",
];
const MANAGED_CONFIG_PATH = "config.json";
const MANAGED_ENV_PATH = "env.json";
// Values that point at the bb install itself; Multiplex keeps its own.
const DROPPED_CONFIG_VALUE_KEYS: readonly string[] = ["BB_APP_URL"];
const DROPPED_ENV_KEYS: readonly string[] = [
  "BB_APP_URL",
  "BB_DATA_DIR",
  "BB_DEV_APP_PORT",
  "BB_EXTERNAL_URL",
  "BB_HOST_DAEMON_PORT",
  "BB_SERVER_PORT",
  "BB_SERVER_URL",
  "BB_TELEMETRY_URL",
];

export interface ImportBbPaths {
  /** The Multiplex data dir (BB_DATA_DIR of this server). */
  dataDir: string;
  /** The bb data dir to read (`~/.bb` or BB_IMPORT_SOURCE_DIR). */
  sourceDir: string;
}

export interface StageBbImportArgs extends ImportBbPaths {
  overwrite: boolean;
  /** True when this Multiplex already has projects or threads of its own. */
  hasExistingData: () => boolean;
  now: number;
}

export interface ApplyStagedBbImportArgs {
  dataDir: string;
  logger: Pick<ServerLogger, "error" | "info" | "warn">;
  now: number;
}

export type ApplyStagedBbImportResult =
  | { kind: "none" }
  | { kind: "deferred"; reason: string }
  | { kind: "applied"; importedEntries: string[]; replacedDir: string }
  | { kind: "failed"; error: string };

interface PlannedFile {
  relativePath: string;
  absolutePath: string;
  sqliteDatabase: boolean;
}

interface ImportPlan {
  roots: string[];
  files: PlannedFile[];
  skipped: string[];
  sizeBytes: number;
}

function hasErrorCode(error: unknown, code: string): boolean {
  return error instanceof Error && "code" in error && error.code === code;
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function lstatOrNull(path: string) {
  try {
    return await lstat(path);
  } catch (error) {
    if (hasErrorCode(error, "ENOENT") || hasErrorCode(error, "ENOTDIR")) {
      return null;
    }
    throw error;
  }
}

function importDir(dataDir: string): string {
  return join(dataDir, IMPORT_BB_DIR_NAME);
}

function pendingDir(dataDir: string): string {
  return join(importDir(dataDir), PENDING_DIR_NAME);
}

function toAbsolute(root: string, relativePath: string): string {
  return join(root, ...relativePath.split("/"));
}

function isSkipped(relativePath: string): boolean {
  return SKIPPED_ROOTS.some(
    (root) => relativePath === root || relativePath.startsWith(`${root}/`),
  );
}

export function resolveBbImportSourceDir(args: {
  env: NodeJS.ProcessEnv;
  homeDir?: string;
}): string {
  const configured = args.env[IMPORT_BB_SOURCE_DIR_ENV]?.trim();
  if (configured !== undefined && configured.length > 0) {
    return resolve(configured);
  }
  return join(args.homeDir ?? homedir(), BRAND.upstream.dataDirName);
}

async function planImport(sourceDir: string): Promise<ImportPlan> {
  const inventory = await listServerOwnedEntries(sourceDir);
  const plan: ImportPlan = {
    roots: [],
    files: [],
    skipped: [...inventory.skippedPaths],
    sizeBytes: 0,
  };
  for (const entry of inventory.entries) {
    if (isSkipped(entry.path)) {
      plan.skipped.push(entry.path);
      continue;
    }
    if (entry.files.length === 0) {
      continue;
    }
    plan.roots.push(entry.path);
    for (const file of entry.files) {
      plan.files.push({
        relativePath: file.path,
        absolutePath: file.absolutePath,
        sqliteDatabase: file.sqliteDatabase,
      });
      plan.sizeBytes += file.sizeBytes;
      if (file.sqliteDatabase) {
        const wal = await lstatOrNull(`${file.absolutePath}-wal`);
        plan.sizeBytes += wal?.isFile() === true ? wal.size : 0;
      }
    }
  }
  return plan;
}

async function isSourceAvailable(paths: ImportBbPaths): Promise<boolean> {
  if (resolve(paths.sourceDir) === resolve(paths.dataDir)) {
    return false;
  }
  const database = await lstatOrNull(
    join(paths.sourceDir, SERVER_DATABASE_PATH),
  );
  return database?.isFile() === true;
}

async function readImportedMarker(dataDir: string): Promise<boolean> {
  return (
    (await lstatOrNull(join(importDir(dataDir), IMPORTED_MARKER_FILE_NAME))) !==
    null
  );
}

async function isImportPending(dataDir: string): Promise<boolean> {
  return (
    (await lstatOrNull(join(pendingDir(dataDir), MANIFEST_FILE_NAME))) !== null
  );
}

export async function readBbImportStatus(
  paths: ImportBbPaths,
): Promise<MultiplexImportBbStatus> {
  const pendingRestart = await isImportPending(paths.dataDir);
  const alreadyImported =
    pendingRestart || (await readImportedMarker(paths.dataDir));
  const sourceStats = await lstatOrNull(paths.sourceDir);
  const bbDataDir =
    sourceStats?.isDirectory() === true ? paths.sourceDir : null;
  if (!(await isSourceAvailable(paths))) {
    return {
      available: false,
      bbDataDir,
      sizeBytes: 0,
      alreadyImported,
      pendingRestart,
    };
  }
  const plan = await planImport(paths.sourceDir);
  return {
    available: true,
    bbDataDir,
    sizeBytes: plan.sizeBytes,
    alreadyImported,
    pendingRestart,
  };
}

async function hasSqliteWriterState(databasePath: string): Promise<boolean> {
  for (const suffix of SQLITE_WRITER_SIDECAR_SUFFIXES) {
    if ((await lstatOrNull(`${databasePath}${suffix}`)) !== null) {
      return true;
    }
  }
  return false;
}

async function hasSqliteHeader(path: string): Promise<boolean> {
  const handle = await open(path, "r");
  try {
    const buffer = Buffer.alloc(SQLITE_HEADER.length);
    const { bytesRead } = await handle.read(buffer, 0, buffer.length, 0);
    return buffer.subarray(0, bytesRead).toString("latin1") === SQLITE_HEADER;
  } finally {
    await handle.close();
  }
}

type FileStamp = { size: number; mtimeMs: number } | null;

async function stampFile(path: string): Promise<FileStamp> {
  const entry = await lstatOrNull(path);
  return entry?.isFile() === true
    ? { size: entry.size, mtimeMs: entry.mtimeMs }
    : null;
}

async function stampSqliteFiles(databasePath: string): Promise<FileStamp[]> {
  return Promise.all(
    ["", ...SQLITE_WRITER_SIDECAR_SUFFIXES].map((suffix) =>
      stampFile(`${databasePath}${suffix}`),
    ),
  );
}

function sameStamps(left: FileStamp[], right: FileStamp[]): boolean {
  return left.every((stamp, index) => {
    const other = right[index] ?? null;
    return stamp === null || other === null
      ? stamp === other
      : stamp.size === other.size && stamp.mtimeMs === other.mtimeMs;
  });
}

/**
 * Copies the database file and its -wal/-journal into `copyDir` while none of
 * them changes. Returns false when a writer kept changing them.
 */
async function copySqliteFilesWhileQuiet(
  sourcePath: string,
  copyPath: string,
): Promise<boolean> {
  for (let attempt = 0; attempt < SNAPSHOT_COPY_ATTEMPTS; attempt += 1) {
    if (attempt > 0) {
      await new Promise((resolveDelay) =>
        setTimeout(resolveDelay, SNAPSHOT_COPY_RETRY_DELAY_MS),
      );
    }
    const before = await stampSqliteFiles(sourcePath);
    if (before[0] === null) {
      throw new Error(`${sourcePath} is not a file`);
    }
    for (const [index, suffix] of [
      "",
      ...SQLITE_WRITER_SIDECAR_SUFFIXES,
    ].entries()) {
      await rm(`${copyPath}${suffix}`, { force: true });
      if (before[index] !== null) {
        await copyFile(`${sourcePath}${suffix}`, `${copyPath}${suffix}`);
      }
    }
    if (sameStamps(before, await stampSqliteFiles(sourcePath))) {
      return true;
    }
  }
  return false;
}

/**
 * Consistent snapshot of a SQLite database that another process may be
 * writing, without writing anything to the source or its folder.
 *
 * SQLite never opens the source: even a read-only connection writes its read
 * marks to the source's -shm. Instead the main file and its -wal/-journal are
 * copied together while none of them changes (a quiet window; bb's writes are
 * short), then the private copy is opened, which replays a WAL or rolls back a
 * hot journal there, and SQLite's backup API writes a single-file database.
 * The -shm is never read: SQLite rebuilds it from the copied WAL.
 */
export async function snapshotSqliteDatabase(
  sourcePath: string,
  destinationPath: string,
): Promise<void> {
  await mkdir(dirname(destinationPath), { recursive: true });
  const copyDir = join(
    dirname(destinationPath),
    `.snapshot-${randomBytes(6).toString("hex")}`,
  );
  await mkdir(copyDir);
  try {
    const copyPath = join(copyDir, "source.db");
    if (!(await copySqliteFilesWhileQuiet(sourcePath, copyPath))) {
      throw new Error(
        `${BRAND.upstream.productName} kept writing ${sourcePath} while it was being copied. Try again, or quit ${BRAND.upstream.productName} first.`,
      );
    }
    if (
      !(await hasSqliteWriterState(copyPath)) &&
      ((await stat(copyPath)).size === 0 || (await hasSqliteHeader(copyPath)))
    ) {
      await rename(copyPath, destinationPath);
      return;
    }
    const connection = new Database(copyPath, { fileMustExist: true });
    try {
      await connection.backup(destinationPath);
    } finally {
      connection.close();
    }
  } finally {
    await rm(copyDir, { force: true, recursive: true });
  }
}

async function sha256File(path: string): Promise<string> {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) {
    hash.update(chunk as Buffer);
  }
  return hash.digest("hex");
}

function dropKeys(
  value: Record<string, unknown>,
  keys: readonly string[],
): Record<string, unknown> {
  return Object.fromEntries(
    Object.entries(value).filter(([key]) => !keys.includes(key)),
  );
}

function isJsonObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

async function stageManagedJson(
  sourcePath: string,
  destinationPath: string,
  relativePath: string,
): Promise<void> {
  const raw: unknown = JSON.parse(await readFile(sourcePath, "utf8"));
  if (!isJsonObject(raw)) {
    throw new Error(`${sourcePath} is not a JSON object`);
  }
  let sanitized: Record<string, unknown> = raw;
  if (relativePath === MANAGED_CONFIG_PATH && isJsonObject(raw.config)) {
    sanitized = {
      ...raw,
      config: dropKeys(raw.config, DROPPED_CONFIG_VALUE_KEYS),
    };
  }
  if (relativePath === MANAGED_ENV_PATH && isJsonObject(raw.env)) {
    sanitized = { ...raw, env: dropKeys(raw.env, DROPPED_ENV_KEYS) };
  }
  await mkdir(dirname(destinationPath), { recursive: true });
  await writeFile(destinationPath, `${JSON.stringify(sanitized, null, 2)}\n`, {
    mode: 0o600,
  });
}

async function stageFile(file: PlannedFile, filesDir: string): Promise<void> {
  const destination = toAbsolute(filesDir, file.relativePath);
  if (file.sqliteDatabase) {
    await snapshotSqliteDatabase(file.absolutePath, destination);
    if (file.relativePath === SERVER_DATABASE_PATH) {
      forgetServerIdInDatabaseFile(destination);
    }
    return;
  }
  if (
    file.relativePath === MANAGED_CONFIG_PATH ||
    file.relativePath === MANAGED_ENV_PATH
  ) {
    await stageManagedJson(file.absolutePath, destination, file.relativePath);
    return;
  }
  await mkdir(dirname(destination), { recursive: true });
  await copyFile(file.absolutePath, destination, fsConstants.COPYFILE_FICLONE);
}

function readSourceServerHostId(sourceDir: string): Promise<string | null> {
  return readFile(join(sourceDir, HOST_ID_FILE_NAME), "utf8").then(
    (value) => (value.trim().length > 0 ? value.trim() : null),
    () => null,
  );
}

async function assertFreeSpace(dataDir: string, bytes: number): Promise<void> {
  let available: number;
  try {
    const stats = await statfs(dataDir);
    available = Number(stats.bavail) * Number(stats.bsize);
  } catch {
    return;
  }
  if (available < bytes * FREE_SPACE_HEADROOM) {
    throw new Error(
      `Not enough free disk space to copy ${String(bytes)} bytes from bb (${String(available)} bytes free).`,
    );
  }
}

let stagingInFlight: Promise<MultiplexImportBbResult> | null = null;

/** Copies the bb data dir into the Multiplex data dir's import staging area. */
export function stageBbImport(
  args: StageBbImportArgs,
): Promise<MultiplexImportBbResult> {
  if (stagingInFlight !== null) {
    return Promise.resolve({
      ok: false,
      copied: [],
      skipped: [],
      error: "An import from bb is already running.",
    });
  }
  const run = stageBbImportOnce(args).finally(() => {
    stagingInFlight = null;
  });
  stagingInFlight = run;
  return run;
}

function failure(
  error: string,
  skipped: string[] = [],
): MultiplexImportBbResult {
  return { ok: false, copied: [], skipped, error };
}

async function stageBbImportOnce(
  args: StageBbImportArgs,
): Promise<MultiplexImportBbResult> {
  const dataDir = resolve(args.dataDir);
  const sourceDir = resolve(args.sourceDir);
  if (sourceDir === dataDir) {
    return failure(
      `${sourceDir} is this ${BRAND.productName} data directory; there is nothing to import.`,
    );
  }
  if (!(await isSourceAvailable({ dataDir, sourceDir }))) {
    return failure(`No bb data was found at ${sourceDir}.`);
  }
  if (!args.overwrite) {
    if (await isImportPending(dataDir)) {
      return failure(
        `An import from bb is already waiting for ${BRAND.productName} to restart. To copy it again, ${OVERWRITE_HINT}.`,
      );
    }
    if (await readImportedMarker(dataDir)) {
      return failure(
        `bb data was already imported. To import it again, ${OVERWRITE_HINT}.`,
      );
    }
    if (args.hasExistingData()) {
      return failure(
        `${BRAND.productName} already has projects or threads. To replace them with bb's, ${OVERWRITE_HINT}; the current data is kept in ${join(importDir(dataDir), "replaced-<time>")}.`,
      );
    }
  }

  const plan = await planImport(sourceDir);
  if (!plan.files.some((file) => file.relativePath === SERVER_DATABASE_PATH)) {
    return failure(`No bb server database was found at ${sourceDir}.`);
  }
  try {
    await mkdir(importDir(dataDir), { recursive: true });
    await assertFreeSpace(importDir(dataDir), plan.sizeBytes);
  } catch (error) {
    return failure(errorMessage(error), plan.skipped);
  }

  const stagingDir = join(
    importDir(dataDir),
    `.staging-${randomBytes(6).toString("hex")}`,
  );
  const filesDir = join(stagingDir, STAGED_FILES_DIR_NAME);
  try {
    const entries: ServerArchiveManifest["entries"] = [];
    for (const file of plan.files) {
      await stageFile(file, filesDir);
      const staged = toAbsolute(filesDir, file.relativePath);
      entries.push({
        path: file.relativePath,
        size: (await stat(staged)).size,
        sha256: await sha256File(staged),
      });
    }
    const manifest = serverArchiveManifestSchema.parse({
      format: SERVER_ARCHIVE_FORMAT,
      version: SERVER_ARCHIVE_VERSION,
      createdAt: args.now,
      bbVersion: BRAND.upstream.productName,
      protocolVersion: HOST_DAEMON_PROTOCOL_VERSION,
      migrationCount: 0,
      sourceDataDir: sourceDir,
      sourceServerHostId: await readSourceServerHostId(sourceDir),
      serverMoveExperiment: true,
      entries,
    } satisfies ServerArchiveManifest);
    await writeFile(
      join(stagingDir, MANIFEST_FILE_NAME),
      `${JSON.stringify(manifest, null, 2)}\n`,
      { mode: 0o600 },
    );
    // The manifest is what marks a stage complete; swap the whole folder in.
    await rm(pendingDir(dataDir), { force: true, recursive: true });
    await rename(stagingDir, pendingDir(dataDir));
  } catch (error) {
    await rm(stagingDir, { force: true, recursive: true });
    return failure(
      `Could not copy bb data: ${errorMessage(error)}`,
      plan.skipped,
    );
  }
  await rm(join(importDir(dataDir), LAST_ERROR_FILE_NAME), { force: true });
  return {
    ok: true,
    copied: plan.roots,
    skipped: plan.skipped,
    restartRequired: true,
  };
}

async function moveIfExists(from: string, to: string): Promise<boolean> {
  if ((await lstatOrNull(from)) === null) {
    return false;
  }
  await mkdir(dirname(to), { recursive: true });
  await rename(from, to);
  return true;
}

async function moveDatabaseAside(
  dataDir: string,
  replacedDir: string,
): Promise<void> {
  for (const suffix of ["", ...SQLITE_SIDECAR_SUFFIXES]) {
    const name = `${SERVER_DATABASE_PATH}${suffix}`;
    await moveIfExists(join(dataDir, name), join(replacedDir, name));
  }
}

async function restoreDatabase(
  dataDir: string,
  replacedDir: string,
): Promise<void> {
  for (const suffix of ["", ...SQLITE_SIDECAR_SUFFIXES]) {
    const name = `${SERVER_DATABASE_PATH}${suffix}`;
    await moveIfExists(join(replacedDir, name), join(dataDir, name));
  }
}

async function readPendingManifest(
  dataDir: string,
): Promise<ServerArchiveManifest | null> {
  let text: string;
  try {
    text = await readFile(
      join(pendingDir(dataDir), MANIFEST_FILE_NAME),
      "utf8",
    );
  } catch (error) {
    if (hasErrorCode(error, "ENOENT")) {
      return null;
    }
    throw error;
  }
  return serverArchiveManifestSchema.parse(JSON.parse(text));
}

async function removeEmptyDir(path: string): Promise<void> {
  try {
    if ((await readdir(path)).length === 0) {
      await rm(path, { recursive: true, force: true });
    }
  } catch {
    // Already gone.
  }
}

async function recordFailure(
  args: ApplyStagedBbImportArgs,
  error: unknown,
): Promise<ApplyStagedBbImportResult> {
  const message = errorMessage(error);
  args.logger.error(
    { err: error, dataDir: args.dataDir },
    "Could not apply the import from bb; starting with the existing data",
  );
  await mkdir(importDir(args.dataDir), { recursive: true });
  await writeFile(
    join(importDir(args.dataDir), LAST_ERROR_FILE_NAME),
    `${JSON.stringify({ version: 1, failedAt: args.now, error: message }, null, 2)}\n`,
  ).catch(() => undefined);
  await rm(pendingDir(args.dataDir), { force: true, recursive: true });
  return { kind: "failed", error: message };
}

/**
 * Installs a staged import from bb. Call at server start before the
 * database opens (and before refuseInterruptedServerImport).
 */
export async function applyStagedBbImportAtBoot(
  args: ApplyStagedBbImportArgs,
): Promise<ApplyStagedBbImportResult> {
  const dataDir = resolve(args.dataDir);
  let manifest: ServerArchiveManifest | null;
  try {
    manifest = await readPendingManifest(dataDir);
  } catch (error) {
    return recordFailure(args, error);
  }
  if (manifest === null) {
    return { kind: "none" };
  }
  if ((await readServerImportJournalStatus(dataDir)).kind === "interrupted") {
    const reason =
      "An interrupted server import must be resolved first; the import from bb stays staged.";
    args.logger.warn({ dataDir }, reason);
    return { kind: "deferred", reason };
  }
  if ((await readServerImportFile(dataDir)) !== null) {
    const reason =
      "Another server import is still finishing; the import from bb stays staged.";
    args.logger.warn({ dataDir }, reason);
    return { kind: "deferred", reason };
  }

  const replacedDir = join(importDir(dataDir), `replaced-${String(args.now)}`);
  try {
    await moveDatabaseAside(dataDir, replacedDir);
  } catch (error) {
    await restoreDatabase(dataDir, replacedDir).catch(() => undefined);
    return recordFailure(args, error);
  }

  let importedEntries: string[];
  try {
    const installed = await installImportedServerFiles({
      stagingDir: pendingDir(dataDir),
      dataDir,
      manifest,
      localServerUrl: null,
    });
    importedEntries = installed.importedEntries;
  } catch (error) {
    // installImportedServerFiles already rolled back what it installed.
    await restoreDatabase(dataDir, replacedDir).catch(() => undefined);
    return recordFailure(args, error);
  }

  try {
    await writeServerConnectHoldFile(dataDir, {
      version: 1,
      reason: "manual-import",
      createdAt: args.now,
    });
    await writeServerImportFile(dataDir, {
      version: 1,
      kind: "manual",
      moveId: null,
      activationToken: null,
      sourceDataDir: manifest.sourceDataDir,
      sourceServerHostId: manifest.sourceServerHostId,
      targetHostId: null,
      serverUrl: null,
      importedEntries,
      createdAt: args.now,
      fixupsAppliedAt: null,
    });
  } catch (error) {
    await removeServerConnectHoldFile(dataDir).catch(() => undefined);
    await rollBackServerImport(dataDir).catch(() => undefined);
    await restoreDatabase(dataDir, replacedDir).catch(() => undefined);
    return recordFailure(args, error);
  }

  await removeServerImportJournalFile(dataDir);
  await moveIfExists(
    join(dataDir, SERVER_IMPORT_BACKUP_DIR_NAME),
    join(replacedDir, "files"),
  );
  await removeEmptyDir(replacedDir);
  await writeFile(
    join(importDir(dataDir), IMPORTED_MARKER_FILE_NAME),
    `${JSON.stringify(
      {
        version: 1,
        importedAt: args.now,
        sourceDataDir: manifest.sourceDataDir,
        importedEntries,
        replacedDir,
      },
      null,
      2,
    )}\n`,
  );
  await rm(pendingDir(dataDir), { force: true, recursive: true });
  args.logger.info(
    { dataDir, importedEntries: importedEntries.length, replacedDir },
    "Imported bb data",
  );
  return { kind: "applied", importedEntries, replacedDir };
}
