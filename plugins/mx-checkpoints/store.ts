import type Database from "better-sqlite3";
import type {
  CheckpointStatus,
  CheckpointView,
  FileChange,
  RestoreView,
} from "./contract.js";

export const MIGRATIONS = [
  `CREATE TABLE checkpoints (
    thread_id TEXT NOT NULL,
    turn INTEGER NOT NULL,
    environment_id TEXT,
    host_id TEXT,
    root TEXT,
    start_commit TEXT,
    end_commit TEXT,
    start_seq INTEGER,
    end_seq INTEGER,
    footer_seq INTEGER,
    active_seen INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL,
    files TEXT NOT NULL DEFAULT '[]',
    error TEXT,
    created_at INTEGER NOT NULL,
    completed_at INTEGER,
    PRIMARY KEY (thread_id, turn)
  )`,
  `CREATE TABLE restores (
    id TEXT PRIMARY KEY,
    thread_id TEXT NOT NULL,
    environment_id TEXT NOT NULL,
    host_id TEXT NOT NULL,
    root TEXT NOT NULL,
    safety_commit TEXT NOT NULL,
    label TEXT NOT NULL,
    created_at INTEGER NOT NULL
  )`,
  `CREATE INDEX restores_thread ON restores (thread_id, created_at)`,
];

export interface CheckpointRow {
  threadId: string;
  turn: number;
  environmentId: string | null;
  hostId: string | null;
  root: string | null;
  startCommit: string | null;
  endCommit: string | null;
  startSeq: number | null;
  endSeq: number | null;
  footerSeq: number | null;
  activeSeen: boolean;
  status: CheckpointStatus;
  files: FileChange[];
  error: string | null;
  createdAt: number;
  completedAt: number | null;
}

export interface RestoreRow {
  id: string;
  threadId: string;
  environmentId: string;
  hostId: string;
  root: string;
  safetyCommit: string;
  label: string;
  createdAt: number;
}

interface RawCheckpoint {
  thread_id: string;
  turn: number;
  environment_id: string | null;
  host_id: string | null;
  root: string | null;
  start_commit: string | null;
  end_commit: string | null;
  start_seq: number | null;
  end_seq: number | null;
  footer_seq: number | null;
  active_seen: number;
  status: string;
  files: string;
  error: string | null;
  created_at: number;
  completed_at: number | null;
}

interface RawRestore {
  id: string;
  thread_id: string;
  environment_id: string;
  host_id: string;
  root: string;
  safety_commit: string;
  label: string;
  created_at: number;
}

function parseFiles(text: string): FileChange[] {
  try {
    const value: unknown = JSON.parse(text);
    return Array.isArray(value) ? (value as FileChange[]) : [];
  } catch {
    return [];
  }
}

function toStatus(value: string): CheckpointStatus {
  return value === "done" || value === "failed" ? value : "running";
}

function toRow(raw: RawCheckpoint): CheckpointRow {
  return {
    threadId: raw.thread_id,
    turn: raw.turn,
    environmentId: raw.environment_id,
    hostId: raw.host_id,
    root: raw.root,
    startCommit: raw.start_commit,
    endCommit: raw.end_commit,
    startSeq: raw.start_seq,
    endSeq: raw.end_seq,
    footerSeq: raw.footer_seq,
    activeSeen: raw.active_seen === 1,
    status: toStatus(raw.status),
    files: parseFiles(raw.files),
    error: raw.error,
    createdAt: raw.created_at,
    completedAt: raw.completed_at,
  };
}

function toRestore(raw: RawRestore): RestoreRow {
  return {
    id: raw.id,
    threadId: raw.thread_id,
    environmentId: raw.environment_id,
    hostId: raw.host_id,
    root: raw.root,
    safetyCommit: raw.safety_commit,
    label: raw.label,
    createdAt: raw.created_at,
  };
}

export function toView(row: CheckpointRow): CheckpointView {
  return {
    threadId: row.threadId,
    turn: row.turn,
    status: row.status,
    environmentId: row.environmentId,
    hasStart: row.startCommit !== null,
    hasEnd: row.endCommit !== null,
    startSeq: row.startSeq,
    endSeq: row.endSeq,
    footerSeq: row.footerSeq,
    files: row.files,
    error: row.error,
    createdAt: row.createdAt,
    completedAt: row.completedAt,
  };
}

export function toRestoreView(row: RestoreRow): RestoreView {
  return {
    id: row.id,
    threadId: row.threadId,
    label: row.label,
    createdAt: row.createdAt,
  };
}

export type CheckpointPatch = Partial<
  Omit<CheckpointRow, "threadId" | "turn" | "createdAt">
>;

const COLUMN: Record<keyof CheckpointPatch, string> = {
  environmentId: "environment_id",
  hostId: "host_id",
  root: "root",
  startCommit: "start_commit",
  endCommit: "end_commit",
  startSeq: "start_seq",
  endSeq: "end_seq",
  footerSeq: "footer_seq",
  activeSeen: "active_seen",
  status: "status",
  files: "files",
  error: "error",
  completedAt: "completed_at",
};

function columnValue(key: keyof CheckpointPatch, value: unknown): unknown {
  if (key === "files") return JSON.stringify(value);
  if (key === "activeSeen") return value === true ? 1 : 0;
  return value;
}

export class CheckpointStore {
  constructor(private readonly db: Database.Database) {}

  list(threadId: string): CheckpointRow[] {
    return (
      this.db
        .prepare(
          "SELECT * FROM checkpoints WHERE thread_id = ? ORDER BY turn ASC",
        )
        .all(threadId) as RawCheckpoint[]
    ).map(toRow);
  }

  get(threadId: string, turn: number): CheckpointRow | null {
    const raw = this.db
      .prepare("SELECT * FROM checkpoints WHERE thread_id = ? AND turn = ?")
      .get(threadId, turn) as RawCheckpoint | undefined;
    return raw === undefined ? null : toRow(raw);
  }

  open(threadId: string): CheckpointRow | null {
    const raw = this.db
      .prepare(
        "SELECT * FROM checkpoints WHERE thread_id = ? AND status = 'running' ORDER BY turn DESC LIMIT 1",
      )
      .get(threadId) as RawCheckpoint | undefined;
    return raw === undefined ? null : toRow(raw);
  }

  previous(threadId: string, turn: number): CheckpointRow | null {
    const raw = this.db
      .prepare(
        "SELECT * FROM checkpoints WHERE thread_id = ? AND turn < ? AND end_commit IS NOT NULL ORDER BY turn DESC LIMIT 1",
      )
      .get(threadId, turn) as RawCheckpoint | undefined;
    return raw === undefined ? null : toRow(raw);
  }

  create(args: {
    threadId: string;
    environmentId: string | null;
    hostId: string | null;
    root: string | null;
    createdAt: number;
  }): CheckpointRow {
    const next = (
      this.db
        .prepare(
          "SELECT COALESCE(MAX(turn), 0) + 1 AS next FROM checkpoints WHERE thread_id = ?",
        )
        .get(args.threadId) as { next: number }
    ).next;
    this.db
      .prepare(
        `INSERT INTO checkpoints (thread_id, turn, environment_id, host_id, root, status, created_at)
         VALUES (?, ?, ?, ?, ?, 'running', ?)`,
      )
      .run(
        args.threadId,
        next,
        args.environmentId,
        args.hostId,
        args.root,
        args.createdAt,
      );
    const row = this.get(args.threadId, next);
    if (row === null) throw new Error("checkpoint row was not written");
    return row;
  }

  update(threadId: string, turn: number, patch: CheckpointPatch): void {
    const keys = (Object.keys(patch) as Array<keyof CheckpointPatch>).filter(
      (key) => patch[key] !== undefined,
    );
    if (keys.length === 0) return;
    const assignments = keys.map((key) => `${COLUMN[key]} = ?`).join(", ");
    this.db
      .prepare(
        `UPDATE checkpoints SET ${assignments} WHERE thread_id = ? AND turn = ?`,
      )
      .run(...keys.map((key) => columnValue(key, patch[key])), threadId, turn);
  }

  removeAfterSeq(
    threadId: string,
    seq: number,
    keepTurn: number | null,
  ): number {
    return this.db
      .prepare(
        `DELETE FROM checkpoints WHERE thread_id = ? AND turn IS NOT ?
         AND status != 'running' AND COALESCE(end_seq, start_seq, -1) > ?`,
      )
      .run(threadId, keepTurn, seq).changes;
  }

  removeThread(threadId: string): CheckpointRow[] {
    const rows = this.list(threadId);
    this.db
      .prepare("DELETE FROM checkpoints WHERE thread_id = ?")
      .run(threadId);
    this.db.prepare("DELETE FROM restores WHERE thread_id = ?").run(threadId);
    return rows;
  }

  addRestore(row: RestoreRow): void {
    this.db
      .prepare(
        `INSERT INTO restores (id, thread_id, environment_id, host_id, root, safety_commit, label, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
      )
      .run(
        row.id,
        row.threadId,
        row.environmentId,
        row.hostId,
        row.root,
        row.safetyCommit,
        row.label,
        row.createdAt,
      );
  }

  restores(threadId: string): RestoreRow[] {
    return (
      this.db
        .prepare(
          "SELECT * FROM restores WHERE thread_id = ? ORDER BY created_at DESC LIMIT 20",
        )
        .all(threadId) as RawRestore[]
    ).map(toRestore);
  }

  restore(threadId: string, id: string): RestoreRow | null {
    const raw = this.db
      .prepare("SELECT * FROM restores WHERE thread_id = ? AND id = ?")
      .get(threadId, id) as RawRestore | undefined;
    return raw === undefined ? null : toRestore(raw);
  }

  removeRestore(threadId: string, id: string): void {
    this.db
      .prepare("DELETE FROM restores WHERE thread_id = ? AND id = ?")
      .run(threadId, id);
  }
}
