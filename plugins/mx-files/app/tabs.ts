import type { JsonValue } from "@get-bb/plugin-sdk/app";

export const SEARCH_TAB_ID = "search";
export const FILES_TAB_ID = "files";
export const ARTIFACTS_TAB_ID = "artifacts";
export const SEARCH_COMMAND_ID = "search-in-files";

export type SearchTarget = { query: string | null };

export const searchTargetContract = {
  validate(value: JsonValue): value is SearchTarget {
    if (typeof value !== "object" || value === null || Array.isArray(value)) {
      return false;
    }
    const query = value.query;
    return (
      query === null || (typeof query === "string" && query.length <= 1_000)
    );
  },
};

export const SEARCH_TAB_REFERENCE = {
  id: SEARCH_TAB_ID,
  context: { kind: "thread" },
  availability: "fixed",
  experimental_target: searchTargetContract,
} as const;

export const FILES_TAB_REFERENCE = {
  id: FILES_TAB_ID,
  context: { kind: "thread" },
  availability: "fixed",
} as const;

export const ARTIFACTS_TAB_REFERENCE = {
  id: ARTIFACTS_TAB_ID,
  context: { kind: "thread" },
  availability: "fixed",
} as const;

export function selectedSearchText(
  selection: string | null | undefined,
): string | null {
  if (selection === null || selection === undefined) return null;
  const trimmed = selection.trim();
  if (trimmed.length === 0 || trimmed.length > 200 || trimmed.includes("\n"))
    return null;
  return trimmed;
}
