import { z } from "zod";

// Multiplex-only routes. Everything here lives under /api/v1/multiplex/ so it
// never collides with upstream bb routes.

/** GET /api/v1/multiplex/import-bb */
export const multiplexImportBbStatusSchema = z.object({
  /** A bb data dir with a server database exists and can be imported. */
  available: z.boolean(),
  /** The bb data dir that would be imported (`~/.bb` by default), or null. */
  bbDataDir: z.string().min(1).nullable(),
  /** Bytes that an import would copy (0 when unavailable). */
  sizeBytes: z.number().int().nonnegative(),
  /** An import already finished, or one is staged and waiting for a restart. */
  alreadyImported: z.boolean(),
  /**
   * Multiplex addition: an import is staged and applies the next time
   * Multiplex restarts. Optional so clients can ignore it.
   */
  pendingRestart: z.boolean().optional(),
});
export type MultiplexImportBbStatus = z.infer<
  typeof multiplexImportBbStatusSchema
>;

/** POST /api/v1/multiplex/import-bb */
export const multiplexImportBbRequestSchema = z
  .object({
    /** Replace Multiplex data that already exists or an earlier import. */
    overwrite: z.boolean().optional(),
  })
  .strict();
export type MultiplexImportBbRequest = z.infer<
  typeof multiplexImportBbRequestSchema
>;

export const multiplexImportBbResultSchema = z.object({
  ok: z.boolean(),
  /** Data-dir-relative paths copied from bb (staged for the next start). */
  copied: z.array(z.string()),
  /** Data-dir-relative paths in the bb data dir that were left out. */
  skipped: z.array(z.string()),
  error: z.string().optional(),
  /**
   * Multiplex addition: true when the copy is staged and Multiplex must
   * restart to finish. Optional so clients can ignore it.
   */
  restartRequired: z.boolean().optional(),
});
export type MultiplexImportBbResult = z.infer<
  typeof multiplexImportBbResultSchema
>;
