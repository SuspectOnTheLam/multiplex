import { defineRpcContract } from "@get-bb/plugin-sdk";
import { z } from "zod";

export const MAX_PATCH_BYTES = 1_000_000;
export const MAX_FILE_PATCH_BYTES = 200_000;

export const fileStatusSchema = z.enum([
  "added",
  "modified",
  "deleted",
  "type",
]);
export type FileStatus = z.infer<typeof fileStatusSchema>;

export const fileChangeSchema = z
  .object({
    path: z.string().min(1),
    status: fileStatusSchema,
    additions: z.number().int().nonnegative().nullable(),
    deletions: z.number().int().nonnegative().nullable(),
  })
  .strict();
export type FileChange = z.infer<typeof fileChangeSchema>;

export const filePatchSchema = z
  .object({
    path: z.string().min(1),
    status: fileStatusSchema,
    patch: z.string().nullable(),
    binary: z.boolean(),
    tooLarge: z.boolean(),
  })
  .strict();
export type FilePatch = z.infer<typeof filePatchSchema>;

const commitSchema = z.string().regex(/^[0-9a-f]{40,64}$/u);
const rootSchema = z.string().min(1);
const refSchema = z
  .string()
  .regex(/^refs\/multiplex\/[A-Za-z0-9._/-]+$/u)
  .refine((ref) => !ref.includes("..") && !ref.endsWith(".lock"));

export const snapshotResultSchema = z
  .object({
    commit: commitSchema,
    tree: commitSchema,
    head: commitSchema.nullable(),
  })
  .strict();
export type SnapshotResult = z.infer<typeof snapshotResultSchema>;

export const restoreResultSchema = z
  .object({
    written: z.number().int().nonnegative(),
    deleted: z.number().int().nonnegative(),
  })
  .strict();
export type RestoreResult = z.infer<typeof restoreResultSchema>;

export const spotlightSessionSchema = z
  .object({
    workspaceRoot: z.string(),
    targetRoot: z.string(),
    baseCommit: commitSchema,
    appliedCommit: commitSchema,
    startedAt: z.number(),
    syncedAt: z.number(),
    error: z.string().nullable(),
    active: z.boolean(),
  })
  .strict();
export type SpotlightSession = z.infer<typeof spotlightSessionSchema>;

export const spotlightTargetSchema = z
  .object({
    targetRoot: z.string().nullable(),
    reason: z.string().nullable(),
  })
  .strict();
export type SpotlightTarget = z.infer<typeof spotlightTargetSchema>;

export const checkpointsHostContract = defineRpcContract({
  snapshot: {
    input: z
      .object({ root: rootSchema, ref: refSchema, message: z.string() })
      .strict(),
    output: snapshotResultSchema,
  },
  changes: {
    input: z
      .object({
        root: rootSchema,
        from: commitSchema.nullable(),
        to: commitSchema,
      })
      .strict(),
    output: z.object({ files: z.array(fileChangeSchema) }).strict(),
  },
  patches: {
    input: z
      .object({
        root: rootSchema,
        from: commitSchema.nullable(),
        to: commitSchema,
      })
      .strict(),
    output: z
      .object({ files: z.array(filePatchSchema), truncated: z.boolean() })
      .strict(),
  },
  restore: {
    input: z
      .object({
        root: rootSchema,
        target: commitSchema,
        current: commitSchema,
        deletions: z.enum(["all", "tracked"]),
      })
      .strict(),
    output: restoreResultSchema,
  },
  deleteRefs: {
    input: z.object({ root: rootSchema, prefix: refSchema }).strict(),
    output: z.object({ deleted: z.number().int().nonnegative() }).strict(),
  },
  spotlightTarget: {
    input: z.object({ workspaceRoot: rootSchema }).strict(),
    output: spotlightTargetSchema,
  },
  spotlightStart: {
    input: z.object({ workspaceRoot: rootSchema }).strict(),
    output: spotlightSessionSchema,
  },
  spotlightStop: {
    input: z.object({ workspaceRoot: rootSchema }).strict(),
    output: z
      .object({ restored: z.boolean(), safetyCommit: commitSchema.nullable() })
      .strict(),
  },
  spotlightStatus: {
    input: z.object({ workspaceRoot: rootSchema }).strict(),
    output: z.object({ session: spotlightSessionSchema.nullable() }).strict(),
  },
});

export const checkpointsHostSignals = {
  spotlightChanged: {
    payload: z.object({ workspaceRoot: z.string() }).strict(),
  },
} as const;

export const checkpointStatusSchema = z.enum(["running", "done", "failed"]);
export type CheckpointStatus = z.infer<typeof checkpointStatusSchema>;

export const checkpointViewSchema = z
  .object({
    threadId: z.string(),
    turn: z.number().int().positive(),
    status: checkpointStatusSchema,
    environmentId: z.string().nullable(),
    hasStart: z.boolean(),
    hasEnd: z.boolean(),
    startSeq: z.number().int().nullable(),
    endSeq: z.number().int().nullable(),
    footerSeq: z.number().int().nullable(),
    files: z.array(fileChangeSchema),
    error: z.string().nullable(),
    createdAt: z.number(),
    completedAt: z.number().nullable(),
  })
  .strict();
export type CheckpointView = z.infer<typeof checkpointViewSchema>;

export const restoreViewSchema = z
  .object({
    id: z.string(),
    threadId: z.string(),
    label: z.string(),
    createdAt: z.number(),
  })
  .strict();
export type RestoreView = z.infer<typeof restoreViewSchema>;

export const restorePointSchema = z.enum(["start", "end"]);
export type RestorePoint = z.infer<typeof restorePointSchema>;

export const spotlightStatusSchema = z
  .object({
    available: z.boolean(),
    reason: z.string().nullable(),
    targetRoot: z.string().nullable(),
    session: spotlightSessionSchema.nullable(),
  })
  .strict();
export type SpotlightStatus = z.infer<typeof spotlightStatusSchema>;

export function threadTag(threadId: string): string {
  return `thread:${threadId}`;
}

export function spotlightTag(environmentId: string): string {
  return `spotlight:${environmentId}`;
}

const threadIdSchema = z.string().min(1);
const turnSchema = z.number().int().positive();

export const checkpointsRpcContract = defineRpcContract({
  list: {
    input: z.object({ threadId: threadIdSchema }).strict(),
    output: z
      .object({
        checkpoints: z.array(checkpointViewSchema),
        restores: z.array(restoreViewSchema),
      })
      .strict(),
    tags: (input) => [threadTag(input.threadId)],
  },
  turnDiff: {
    input: z.object({ threadId: threadIdSchema, turn: turnSchema }).strict(),
    output: z
      .object({ files: z.array(filePatchSchema), truncated: z.boolean() })
      .strict(),
    tags: (input) => [threadTag(input.threadId)],
  },
  restore: {
    input: z
      .object({
        threadId: threadIdSchema,
        turn: turnSchema,
        point: restorePointSchema,
      })
      .strict(),
    output: z
      .object({
        restoreId: z.string(),
        written: z.number(),
        deleted: z.number(),
      })
      .strict(),
  },
  undoRestore: {
    input: z
      .object({ threadId: threadIdSchema, restoreId: z.string() })
      .strict(),
    output: z
      .object({
        restoreId: z.string(),
        written: z.number(),
        deleted: z.number(),
      })
      .strict(),
  },
  rollbackChat: {
    input: z
      .object({
        threadId: threadIdSchema,
        turn: turnSchema,
        sourceSeqEnd: z.number().int().nonnegative(),
      })
      .strict(),
    output: z.object({ threadId: z.string() }).strict(),
  },
  forkToWorkspace: {
    input: z
      .object({
        threadId: threadIdSchema,
        turn: turnSchema,
        sourceSeqEnd: z.number().int().nonnegative(),
      })
      .strict(),
    output: z
      .object({ threadId: z.string(), environmentId: z.string() })
      .strict(),
  },
  spotlightStatus: {
    input: z.object({ environmentId: z.string().min(1) }).strict(),
    output: spotlightStatusSchema,
    tags: (input) => [spotlightTag(input.environmentId)],
  },
  spotlightStart: {
    input: z.object({ environmentId: z.string().min(1) }).strict(),
    output: spotlightStatusSchema,
  },
  spotlightStop: {
    input: z.object({ environmentId: z.string().min(1) }).strict(),
    output: spotlightStatusSchema,
  },
});
