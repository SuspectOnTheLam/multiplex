import type {
  DirectoryEntry,
  FileChange,
  FileListing,
} from "../../contract.js";

export interface TreeNode {
  name: string;
  path: string;
  directory: boolean;
  children: TreeNode[];
  change: FileChange | null;
  changedBelow: number;
  ignored: boolean;
  lazy: boolean;
}

export type TreeRow =
  | { kind: "node"; node: TreeNode; depth: number; expanded: boolean }
  | { kind: "more"; parentPath: string; hidden: number; depth: number }
  | { kind: "loading"; parentPath: string; depth: number };

export const DIRECTORY_ROW_LIMIT = 500;

const collator = new Intl.Collator(undefined, {
  numeric: true,
  sensitivity: "base",
});

function node(name: string, path: string, directory: boolean): TreeNode {
  return {
    name,
    path,
    directory,
    children: [],
    change: null,
    changedBelow: 0,
    ignored: false,
    lazy: false,
  };
}

export function compareNodes(left: TreeNode, right: TreeNode): number {
  if (left.directory !== right.directory) return left.directory ? -1 : 1;
  return (
    collator.compare(left.name, right.name) ||
    (left.name < right.name ? -1 : left.name > right.name ? 1 : 0)
  );
}

function sortTree(root: TreeNode): void {
  const stack = [root];
  while (stack.length > 0) {
    const current = stack.pop();
    if (current === undefined) continue;
    current.children.sort(compareNodes);
    for (const child of current.children)
      if (child.directory) stack.push(child);
  }
}

export function buildTree(listing: FileListing): TreeNode {
  const root = node("", "", true);
  const directories = new Map<string, TreeNode>([["", root]]);
  const directoryFor = (path: string): TreeNode => {
    const existing = directories.get(path);
    if (existing !== undefined) return existing;
    const slash = path.lastIndexOf("/");
    const parent = directoryFor(slash === -1 ? "" : path.slice(0, slash));
    const created = node(
      slash === -1 ? path : path.slice(slash + 1),
      path,
      true,
    );
    parent.children.push(created);
    directories.set(path, created);
    return created;
  };
  const addFile = (path: string): TreeNode | null => {
    if (path === "" || directories.has(path)) return null;
    const slash = path.lastIndexOf("/");
    const parent = directoryFor(slash === -1 ? "" : path.slice(0, slash));
    const file = node(slash === -1 ? path : path.slice(slash + 1), path, false);
    parent.children.push(file);
    return file;
  };
  for (const path of listing.files) {
    const file = addFile(path);
    if (file === null) continue;
    const change = listing.changes[path];
    if (change === undefined) continue;
    file.change = change;
    let slash = path.lastIndexOf("/");
    while (slash !== -1) {
      const parent = directories.get(path.slice(0, slash));
      if (parent !== undefined) parent.changedBelow += 1;
      slash = path.lastIndexOf("/", slash - 1);
    }
    root.changedBelow += 1;
  }
  for (const entry of listing.ignored) {
    if (entry.endsWith("/")) {
      const directory = directoryFor(entry.slice(0, -1));
      directory.ignored = true;
      directory.lazy = directory.children.length === 0;
    } else {
      const file = addFile(entry);
      if (file !== null) file.ignored = true;
    }
  }
  sortTree(root);
  return root;
}

export function nodesFromEntries(
  parentPath: string,
  entries: readonly DirectoryEntry[],
): TreeNode[] {
  return entries
    .map((entry) => {
      const child = node(
        entry.name,
        parentPath === "" ? entry.name : `${parentPath}/${entry.name}`,
        entry.directory,
      );
      child.ignored = true;
      child.lazy = entry.directory;
      return child;
    })
    .sort(compareNodes);
}

export interface FlattenOptions {
  expanded: ReadonlySet<string>;
  loaded: ReadonlyMap<string, readonly TreeNode[]>;
  shown: ReadonlyMap<string, number>;
  rowLimit?: number;
}

export function flattenTree(
  root: TreeNode,
  options: FlattenOptions,
): TreeRow[] {
  const rows: TreeRow[] = [];
  const limit = options.rowLimit ?? DIRECTORY_ROW_LIMIT;
  const visit = (parent: TreeNode, depth: number) => {
    const children = parent.lazy
      ? options.loaded.get(parent.path)
      : parent.children;
    if (children === undefined) {
      rows.push({ kind: "loading", parentPath: parent.path, depth });
      return;
    }
    const cap = options.shown.get(parent.path) ?? limit;
    for (const child of children.slice(0, cap)) {
      const expanded = child.directory && options.expanded.has(child.path);
      rows.push({ kind: "node", node: child, depth, expanded });
      if (expanded) visit(child, depth + 1);
    }
    if (children.length > cap) {
      rows.push({
        kind: "more",
        parentPath: parent.path,
        hidden: children.length - cap,
        depth,
      });
    }
  };
  visit(root, 0);
  return rows;
}

export function filterFiles(
  files: readonly string[],
  query: string,
  limit: number,
): { paths: string[]; total: number } {
  const needle = query.trim().toLowerCase();
  if (needle === "") return { paths: [], total: 0 };
  const hits: { path: string; nameHit: boolean }[] = [];
  for (const path of files) {
    const lower = path.toLowerCase();
    const index = lower.indexOf(needle);
    if (index === -1) continue;
    hits.push({ path, nameHit: index > lower.lastIndexOf("/") });
  }
  hits.sort(
    (left, right) =>
      Number(right.nameHit) - Number(left.nameHit) ||
      left.path.length - right.path.length ||
      (left.path < right.path ? -1 : left.path > right.path ? 1 : 0),
  );
  return {
    paths: hits.slice(0, limit).map((hit) => hit.path),
    total: hits.length,
  };
}

export function parentPaths(path: string): string[] {
  const parents: string[] = [];
  let slash = path.indexOf("/");
  while (slash !== -1) {
    parents.push(path.slice(0, slash));
    slash = path.indexOf("/", slash + 1);
  }
  return parents;
}

const expandedByEnvironment = new Map<string, Set<string>>();

export function rememberedExpanded(environmentId: string): Set<string> {
  let expanded = expandedByEnvironment.get(environmentId);
  if (expanded === undefined) {
    expanded = new Set();
    expandedByEnvironment.set(environmentId, expanded);
  }
  return expanded;
}

export function resetExpandedForTest(): void {
  expandedByEnvironment.clear();
}
