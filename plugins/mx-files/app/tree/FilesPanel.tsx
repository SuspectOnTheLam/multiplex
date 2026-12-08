import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  useRpc,
  type ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import { cn } from "@/lib/utils";
import type {
  FileChange,
  FileListing,
  filesRpcContract,
} from "../../contract.js";
import { baseName, FileContextMenu, useFileActions } from "../file-menu.js";
import {
  errorText,
  useFilesVersion,
  useWorkspace,
  type WorkspaceState,
} from "../workspace.js";
import {
  buildTree,
  DIRECTORY_ROW_LIMIT,
  filterFiles,
  flattenTree,
  nodesFromEntries,
  rememberedExpanded,
  type TreeNode,
  type TreeRow,
} from "./model.js";

const FILTER_LIMIT = 300;
const INDENT_PX = 12;
const ignoredByEnvironment = new Map<string, boolean>();
const EMPTY_LOADED: ReadonlyMap<string, TreeNode[]> = new Map();

const ROW_CLASS =
  "flex h-6 w-full min-w-0 items-center gap-1.5 rounded-md pr-2 text-left text-xs outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring";
const ICON_BUTTON_CLASS =
  "inline-flex size-6 shrink-0 items-center justify-center rounded-md text-muted-foreground outline-none hover:bg-state-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring aria-pressed:bg-state-hover aria-pressed:text-foreground";

export const CHANGE_MARKS: Record<
  FileChange,
  { letter: string; label: string; className: string }
> = {
  modified: { letter: "M", label: "Modified", className: "text-warning-text" },
  deleted: { letter: "D", label: "Deleted", className: "text-diff-removed" },
  untracked: { letter: "U", label: "Untracked", className: "text-diff-added" },
};

export function Note({ children }: { children: ReactNode }) {
  return (
    <p className="px-3 py-3 text-xs leading-relaxed text-muted-foreground">
      {children}
    </p>
  );
}

export function WorkspaceNote({ workspace }: { workspace: WorkspaceState }) {
  if (workspace.status === "archived") {
    return (
      <Note>
        This workspace is archived, so its files are gone from disk. Files its
        chats saved are still in the Artifacts tab.
      </Note>
    );
  }
  if (workspace.status === "missing")
    return <Note>This workspace is not available.</Note>;
  return <Note>Loading…</Note>;
}

export function FilesPanel({ environment }: ExperimentalThreadTabProps) {
  if (environment === null) {
    return (
      <Note>This chat has no workspace, so there are no files to show.</Note>
    );
  }
  return <FilesView environmentId={environment.id} />;
}

function useListing(
  environmentId: string,
  includeIgnored: boolean,
  version: number,
  enabled: boolean,
) {
  const rpc = useRpc<typeof filesRpcContract>();
  const [state, setState] = useState<{
    key: string;
    listing: FileListing | null;
    error: string | null;
  }>({ key: "", listing: null, error: null });
  const [tick, setTick] = useState(0);
  const key = `${environmentId}:${includeIgnored}`;
  useEffect(() => {
    if (!enabled) return;
    let cancelled = false;
    rpc
      .call("listFiles", { environmentId, includeIgnored })
      .then((listing) => {
        if (!cancelled) setState({ key, listing, error: null });
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setState((current) => ({
            key,
            listing: current.key === key ? current.listing : null,
            error: errorText(error),
          }));
        }
      });
    return () => {
      cancelled = true;
    };
  }, [enabled, environmentId, includeIgnored, key, rpc, tick, version]);
  const current = state.key === key;
  return {
    listing: current ? state.listing : null,
    error: current ? state.error : null,
    reload: () => setTick((value) => value + 1),
  };
}

function FilesView({ environmentId }: { environmentId: string }) {
  const workspace = useWorkspace(environmentId);
  const version = useFilesVersion(environmentId, workspace);
  const rpc = useRpc<typeof filesRpcContract>();
  const actions = useFileActions();
  const [includeIgnored, setIncludeIgnored] = useState(
    () => ignoredByEnvironment.get(environmentId) ?? false,
  );
  const [filter, setFilter] = useState("");
  const [expanded, setExpanded] = useState<Set<string>>(
    () => new Set(rememberedExpanded(environmentId)),
  );
  const [loadedState, setLoaded] = useState<{
    stamp: string;
    map: Map<string, TreeNode[]>;
  }>(() => ({ stamp: "", map: new Map() }));
  const [shown, setShown] = useState<Map<string, number>>(() => new Map());
  const requested = useRef<{ stamp: string; paths: Set<string> }>({
    stamp: "",
    paths: new Set(),
  });
  const ready = workspace.status === "ready";
  const { listing, error, reload } = useListing(
    environmentId,
    includeIgnored,
    version,
    ready,
  );
  const tree = useMemo(
    () => (listing === null ? null : buildTree(listing)),
    [listing],
  );

  const stamp = `${version}:${includeIgnored}`;
  const loaded = loadedState.stamp === stamp ? loadedState.map : EMPTY_LOADED;

  useEffect(() => {
    const remembered = rememberedExpanded(environmentId);
    remembered.clear();
    for (const path of expanded) remembered.add(path);
  }, [environmentId, expanded]);

  const rows = useMemo(
    () => (tree === null ? [] : flattenTree(tree, { expanded, loaded, shown })),
    [expanded, loaded, shown, tree],
  );

  useEffect(() => {
    if (requested.current.stamp !== stamp)
      requested.current = { stamp, paths: new Set() };
    const store = (parentPath: string, nodes: TreeNode[]) =>
      setLoaded((current) => ({
        stamp,
        map: new Map(current.stamp === stamp ? current.map : undefined).set(
          parentPath,
          nodes,
        ),
      }));
    for (const row of rows) {
      if (row.kind !== "loading" || requested.current.paths.has(row.parentPath))
        continue;
      const parentPath = row.parentPath;
      requested.current.paths.add(parentPath);
      rpc
        .call("listDirectory", { environmentId, path: parentPath })
        .then((result) =>
          store(parentPath, nodesFromEntries(parentPath, result.entries)),
        )
        .catch(() => store(parentPath, []));
    }
  }, [environmentId, rows, rpc, stamp]);

  if (workspace.status !== "ready")
    return <WorkspaceNote workspace={workspace} />;
  const root = workspace.root;

  const toggle = (path: string) => {
    setExpanded((current) => {
      const next = new Set(current);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  };
  const toggleIgnored = () => {
    const next = !includeIgnored;
    ignoredByEnvironment.set(environmentId, next);
    setIncludeIgnored(next);
  };
  const filtered =
    listing === null ? null : filterFiles(listing.files, filter, FILTER_LIMIT);
  const changedCount =
    listing === null ? 0 : Object.keys(listing.changes).length;

  return (
    <div
      data-mx-files-tree={environmentId}
      className="flex h-full min-h-0 flex-col bg-sidebar text-sm"
    >
      <div className="flex h-9 shrink-0 items-center gap-1 border-b border-border-hairline px-2">
        <Icon
          name="Search"
          aria-hidden="true"
          className="size-3.5 shrink-0 text-muted-foreground"
        />
        <input
          type="search"
          aria-label="Filter files"
          placeholder="Filter files"
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
          className="h-7 min-w-0 flex-1 bg-transparent text-xs text-foreground outline-none placeholder:text-muted-foreground"
        />
        <button
          type="button"
          aria-pressed={includeIgnored}
          aria-label="Show ignored files"
          title="Show ignored files"
          className={ICON_BUTTON_CLASS}
          onClick={toggleIgnored}
        >
          <Icon
            name={includeIgnored ? "Eye" : "EyeOff"}
            aria-hidden="true"
            className="size-3.5"
          />
        </button>
        <button
          type="button"
          aria-label="Refresh files"
          title="Refresh"
          className={ICON_BUTTON_CLASS}
          onClick={reload}
        >
          <Icon name="RotateCcw" aria-hidden="true" className="size-3.5" />
        </button>
      </div>
      {listing === null ? (
        error === null ? (
          <Note>Loading files…</Note>
        ) : (
          <Note>{error}</Note>
        )
      ) : (
        <>
          <div className="flex h-6 shrink-0 items-center gap-2 px-3 text-2xs text-muted-foreground">
            <span data-mx-files-count className="tabular-nums">
              {listing.files.length.toLocaleString()} files
              {changedCount > 0
                ? ` · ${changedCount.toLocaleString()} changed`
                : ""}
            </span>
            {listing.truncated ? <span>· list cut short</span> : null}
            {error === null ? null : (
              <span className="truncate text-destructive-text">· {error}</span>
            )}
          </div>
          {filtered !== null && filter.trim() !== "" ? (
            <FilteredList
              environmentId={environmentId}
              root={root}
              paths={filtered.paths}
              total={filtered.total}
              changes={listing.changes}
              onOpen={(path) => actions.open(environmentId, path)}
            />
          ) : (
            <TreeRows
              environmentId={environmentId}
              root={root}
              rows={rows}
              onToggle={toggle}
              onOpen={(path) => actions.open(environmentId, path)}
              onShowMore={(parentPath) =>
                setShown((current) =>
                  new Map(current).set(
                    parentPath,
                    (current.get(parentPath) ?? DIRECTORY_ROW_LIMIT) +
                      DIRECTORY_ROW_LIMIT,
                  ),
                )
              }
            />
          )}
        </>
      )}
    </div>
  );
}

function ChangeMark({ change }: { change: FileChange | null }) {
  if (change === null) return null;
  const mark = CHANGE_MARKS[change];
  return (
    <span
      title={mark.label}
      className={cn(
        "ml-auto shrink-0 text-2xs font-medium tabular-nums",
        mark.className,
      )}
    >
      {mark.letter}
    </span>
  );
}

function TreeRows({
  environmentId,
  root,
  rows,
  onToggle,
  onOpen,
  onShowMore,
}: {
  environmentId: string;
  root: string;
  rows: readonly TreeRow[];
  onToggle(path: string): void;
  onOpen(path: string): void;
  onShowMore(parentPath: string): void;
}) {
  if (rows.length === 0) return <Note>No files in this workspace.</Note>;
  return (
    <ul
      role="tree"
      aria-label="All files"
      className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-2"
    >
      {rows.map((row) => {
        const indent = { paddingLeft: `${row.depth * INDENT_PX + 6}px` };
        if (row.kind === "loading") {
          return (
            <li
              key={`loading:${row.parentPath}`}
              style={indent}
              className="h-6 text-2xs leading-6 text-muted-foreground"
            >
              Loading…
            </li>
          );
        }
        if (row.kind === "more") {
          return (
            <li key={`more:${row.parentPath}`}>
              <button
                type="button"
                style={indent}
                className={cn(ROW_CLASS, "text-muted-foreground")}
                onClick={() => onShowMore(row.parentPath)}
              >
                Show{" "}
                {Math.min(row.hidden, DIRECTORY_ROW_LIMIT).toLocaleString()}{" "}
                more of {row.hidden.toLocaleString()}
              </button>
            </li>
          );
        }
        const { node } = row;
        const label = [
          node.name,
          node.change === null ? null : CHANGE_MARKS[node.change].label,
          node.ignored ? "ignored" : null,
        ]
          .filter((part) => part !== null)
          .join(", ");
        return (
          <li
            key={node.path}
            role="treeitem"
            aria-expanded={node.directory ? row.expanded : undefined}
            aria-selected={false}
          >
            <FileContextMenu
              target={{
                environmentId,
                root,
                path: node.path,
                directory: node.directory,
              }}
              onToggle={() => onToggle(node.path)}
            >
              <button
                type="button"
                aria-label={label}
                title={node.path}
                data-mx-files-path={node.path}
                style={indent}
                className={cn(
                  ROW_CLASS,
                  node.ignored && "text-muted-foreground",
                )}
                onClick={() =>
                  node.directory ? onToggle(node.path) : onOpen(node.path)
                }
              >
                <Icon
                  name={
                    node.directory
                      ? row.expanded
                        ? "ChevronDown"
                        : "ChevronRight"
                      : "File"
                  }
                  aria-hidden="true"
                  className="size-3.5 shrink-0 text-muted-foreground"
                />
                <span
                  className={cn(
                    "truncate",
                    node.change === "deleted" && "line-through",
                  )}
                >
                  {node.name}
                </span>
                {node.directory && node.changedBelow > 0 ? (
                  <span
                    title={`${node.changedBelow} changed`}
                    className="ml-auto size-1.5 shrink-0 rounded-full bg-warning-text"
                  />
                ) : (
                  <ChangeMark change={node.change} />
                )}
              </button>
            </FileContextMenu>
          </li>
        );
      })}
    </ul>
  );
}

function FilteredList({
  environmentId,
  root,
  paths,
  total,
  changes,
  onOpen,
}: {
  environmentId: string;
  root: string;
  paths: readonly string[];
  total: number;
  changes: FileListing["changes"];
  onOpen(path: string): void;
}) {
  if (paths.length === 0) return <Note>No file path matches.</Note>;
  return (
    <ul
      aria-label="Matching files"
      className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-2"
    >
      {paths.map((path) => {
        const slash = path.lastIndexOf("/");
        return (
          <li key={path}>
            <FileContextMenu
              target={{ environmentId, root, path, directory: false }}
            >
              <button
                type="button"
                title={path}
                data-mx-files-path={path}
                className={cn(ROW_CLASS, "pl-1.5")}
                onClick={() => onOpen(path)}
              >
                <Icon
                  name="File"
                  aria-hidden="true"
                  className="size-3.5 shrink-0 text-muted-foreground"
                />
                <span className="flex min-w-0 items-baseline gap-1.5">
                  <span className="shrink-0">{baseName(path)}</span>
                  {slash === -1 ? null : (
                    <span className="truncate text-2xs text-muted-foreground">
                      {path.slice(0, slash)}
                    </span>
                  )}
                </span>
                <ChangeMark change={changes[path] ?? null} />
              </button>
            </FileContextMenu>
          </li>
        );
      })}
      {total > paths.length ? (
        <li className="px-1.5 py-1 text-2xs text-muted-foreground">
          {(total - paths.length).toLocaleString()} more; type more of the path
          to narrow it.
        </li>
      ) : null}
    </ul>
  );
}
