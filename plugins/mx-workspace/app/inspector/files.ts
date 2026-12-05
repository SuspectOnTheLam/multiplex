export interface SplitPath {
  directory: string;
  name: string;
}

export function splitPath(path: string): SplitPath {
  const slash = path.lastIndexOf("/");
  return slash === -1
    ? { directory: "", name: path }
    : { directory: path.slice(0, slash + 1), name: path.slice(slash + 1) };
}

export type FileChangeKind = "added" | "deleted" | "renamed" | "modified";

export function fileChangeKind(status: string): FileChangeKind {
  if (status === "A" || status === "??" || status === "?") return "added";
  if (status === "D") return "deleted";
  if (status === "R" || status === "C") return "renamed";
  return "modified";
}

export const FILE_CHANGE_LABELS: Record<FileChangeKind, string> = {
  added: "Added",
  deleted: "Deleted",
  renamed: "Renamed",
  modified: "Modified",
};
