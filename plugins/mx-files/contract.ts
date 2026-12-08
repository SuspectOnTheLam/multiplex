import { defineRpcContract } from "@get-bb/plugin-sdk";
import { z } from "zod";

export const SEARCH_DEFAULT_MAX_RESULTS = 2_000;
export const SEARCH_MAX_RESULTS = 5_000;
export const SEARCH_MAX_PER_FILE = 200;
export const SEARCH_MAX_QUERY_LENGTH = 1_000;
export const SEARCH_MAX_GLOBS = 32;
export const SEARCH_MAX_GLOB_LENGTH = 256;
export const LIST_MAX_FILES = 50_000;
export const LIST_MAX_IGNORED = 5_000;
export const DIRECTORY_MAX_ENTRIES = 2_000;
export const FILES_CHANGED_CHANNEL = "files-changed";

const globsSchema = z
  .array(z.string().min(1).max(SEARCH_MAX_GLOB_LENGTH))
  .max(SEARCH_MAX_GLOBS);

export const searchOptionsSchema = z
  .object({
    query: z.string().min(1).max(SEARCH_MAX_QUERY_LENGTH),
    caseSensitive: z.boolean(),
    wholeWord: z.boolean(),
    regex: z.boolean(),
    include: globsSchema,
    exclude: globsSchema,
    includeIgnored: z.boolean(),
    maxResults: z.number().int().min(1).max(SEARCH_MAX_RESULTS).optional(),
  })
  .strict();
export type SearchOptions = z.infer<typeof searchOptionsSchema>;

export const searchEngineSchema = z.enum(["ripgrep", "git-grep", "scan"]);
export type SearchEngine = z.infer<typeof searchEngineSchema>;

export const searchMatchSchema = z
  .object({
    line: z.number().int().positive(),
    column: z.number().int().positive(),
    preview: z.string(),
    ranges: z.array(z.tuple([z.number().int(), z.number().int()])),
  })
  .strict();
export type SearchMatch = z.infer<typeof searchMatchSchema>;

export const searchFileSchema = z
  .object({
    path: z.string(),
    matches: z.array(searchMatchSchema),
    total: z.number().int().nonnegative(),
  })
  .strict();
export type SearchFile = z.infer<typeof searchFileSchema>;

export const searchResultSchema = z
  .object({
    engine: searchEngineSchema,
    files: z.array(searchFileSchema),
    matchCount: z.number().int().nonnegative(),
    truncated: z.boolean(),
    error: z.string().nullable(),
    durationMs: z.number().nonnegative(),
  })
  .strict();
export type SearchResult = z.infer<typeof searchResultSchema>;

export const fileChangeSchema = z.enum(["modified", "deleted", "untracked"]);
export type FileChange = z.infer<typeof fileChangeSchema>;

export const listFilesOptionsSchema = z
  .object({ includeIgnored: z.boolean() })
  .strict();

export const fileListingSchema = z
  .object({
    git: z.boolean(),
    files: z.array(z.string()),
    changes: z.record(z.string(), fileChangeSchema),
    ignored: z.array(z.string()),
    truncated: z.boolean(),
  })
  .strict();
export type FileListing = z.infer<typeof fileListingSchema>;

export const directoryEntrySchema = z
  .object({ name: z.string(), directory: z.boolean() })
  .strict();
export type DirectoryEntry = z.infer<typeof directoryEntrySchema>;

export const directoryListingSchema = z
  .object({
    entries: z.array(directoryEntrySchema),
    truncated: z.boolean(),
  })
  .strict();
export type DirectoryListing = z.infer<typeof directoryListingSchema>;

const relativePathSchema = z.string().max(4_096);

export const watchResultSchema = z
  .object({ watching: z.boolean(), message: z.string().nullable() })
  .strict();
export type WatchResult = z.infer<typeof watchResultSchema>;

const rootSchema = z.string().min(1).max(4_096);

export const filesHostContract = defineRpcContract({
  search: {
    input: searchOptionsSchema.extend({ root: rootSchema }).strict(),
    output: searchResultSchema,
  },
  listFiles: {
    input: listFilesOptionsSchema.extend({ root: rootSchema }).strict(),
    output: fileListingSchema,
  },
  listDirectory: {
    input: z.object({ root: rootSchema, path: relativePathSchema }).strict(),
    output: directoryListingSchema,
  },
  watch: {
    input: z.object({ root: rootSchema }).strict(),
    output: watchResultSchema,
  },
});

export const filesHostSignals = {
  changed: {
    payload: z.object({ root: z.string(), rescan: z.boolean() }).strict(),
  },
} as const;

const environmentIdSchema = z.string().min(1).max(256);

export const filesRpcContract = defineRpcContract({
  search: {
    input: searchOptionsSchema
      .extend({ environmentId: environmentIdSchema })
      .strict(),
    output: searchResultSchema,
  },
  listFiles: {
    input: listFilesOptionsSchema
      .extend({ environmentId: environmentIdSchema })
      .strict(),
    output: fileListingSchema,
  },
  listDirectory: {
    input: z
      .object({ environmentId: environmentIdSchema, path: relativePathSchema })
      .strict(),
    output: directoryListingSchema,
  },
  watch: {
    input: z.object({ environmentId: environmentIdSchema }).strict(),
    output: watchResultSchema,
  },
});

export const filesChangedPayloadSchema = z.looseObject({
  hostId: z.string(),
  root: z.string(),
});
export type FilesChangedPayload = z.infer<typeof filesChangedPayloadSchema>;
