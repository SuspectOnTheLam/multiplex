import { useEffect, useMemo, useRef, useState } from "react";
import {
  experimental_useFixedTabTarget as useFixedTabTarget,
  useRpc,
  type ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import { isNonImeKey } from "@/lib/ime-keyboard";
import { cn } from "@/lib/utils";
import type {
  filesRpcContract,
  SearchFile,
  SearchResult,
} from "../../contract.js";
import { baseName, FileContextMenu, useFileActions } from "../file-menu.js";
import { SEARCH_TAB_REFERENCE, type SearchTarget } from "../tabs.js";
import { Note, WorkspaceNote } from "../tree/FilesPanel.js";
import { errorText, useWorkspace } from "../workspace.js";
import {
  ENGINE_LABELS,
  highlightSegments,
  parseGlobList,
  rememberedForm,
  rememberForm,
  resultSummary,
  searchKey,
  type SearchFormState,
} from "./model.js";

export const SEARCH_DEBOUNCE_MS = 300;

const TOGGLE_CLASS =
  "inline-flex h-6 min-w-6 shrink-0 items-center justify-center rounded-md px-1 font-mono text-2xs text-muted-foreground outline-none hover:bg-state-hover hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring aria-pressed:bg-state-active aria-pressed:text-foreground";
const FIELD_CLASS =
  "h-7 w-full min-w-0 rounded-md border border-input bg-background px-2 text-xs text-foreground outline-none placeholder:text-muted-foreground focus-visible:ring-2 focus-visible:ring-ring";

export function SearchPanel({ environment }: ExperimentalThreadTabProps) {
  if (environment === null) {
    return <Note>This chat has no workspace to search.</Note>;
  }
  return <SearchView environmentId={environment.id} />;
}

type SearchState =
  | { status: "idle" }
  | { status: "searching"; previous: SearchResult | null }
  | { status: "done"; result: SearchResult }
  | { status: "failed"; message: string };

interface Completed {
  key: string;
  result: SearchResult | null;
  error: string | null;
}

export function searchState(
  currentKey: string | null,
  completed: Completed | null,
): SearchState {
  if (currentKey === null) return { status: "idle" };
  if (completed === null || completed.key !== currentKey) {
    return { status: "searching", previous: completed?.result ?? null };
  }
  if (completed.error !== null)
    return { status: "failed", message: completed.error };
  return completed.result === null
    ? { status: "searching", previous: null }
    : { status: "done", result: completed.result };
}

function SearchView({ environmentId }: { environmentId: string }) {
  const workspace = useWorkspace(environmentId);
  const rpc = useRpc<typeof filesRpcContract>();
  const actions = useFileActions();
  const target = useFixedTabTarget<SearchTarget>(SEARCH_TAB_REFERENCE);
  const input = useRef<HTMLInputElement>(null);
  const [form, setForm] = useState<SearchFormState>(() =>
    rememberedForm(environmentId),
  );
  const [completed, setCompleted] = useState<Completed | null>(null);
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(
    () => new Set(),
  );
  const [run, setRun] = useState(0);
  const [seenTarget, setSeenTarget] = useState<number | null>(null);
  const ready = workspace.status === "ready";
  const key = searchKey(environmentId, form);
  const currentKey = ready && key !== null ? `${key}#${run}` : null;

  if (target !== null && target.sequence !== seenTarget) {
    setSeenTarget(target.sequence);
    const query = target.target.query;
    if (query !== null && query !== form.query) setForm({ ...form, query });
  }

  const clearTarget = useRef<(() => void) | null>(null);
  useEffect(() => {
    clearTarget.current = target === null ? null : () => target.clear();
  });

  useEffect(() => {
    if (seenTarget === null) return;
    input.current?.focus();
    input.current?.select();
    clearTarget.current?.();
  }, [seenTarget]);

  useEffect(() => {
    rememberForm(environmentId, form);
  }, [environmentId, form]);

  const request = useMemo(
    () =>
      currentKey === null
        ? null
        : {
            key: currentKey,
            input: {
              environmentId,
              query: form.query,
              caseSensitive: form.caseSensitive,
              wholeWord: form.wholeWord,
              regex: form.regex,
              include: parseGlobList(form.include),
              exclude: parseGlobList(form.exclude),
              includeIgnored: form.includeIgnored,
            },
          },
    [
      currentKey,
      environmentId,
      form.query,
      form.caseSensitive,
      form.wholeWord,
      form.regex,
      form.include,
      form.exclude,
      form.includeIgnored,
    ],
  );

  useEffect(() => {
    if (request === null) return;
    let cancelled = false;
    const timer = setTimeout(() => {
      rpc
        .call("search", request.input)
        .then((result) => {
          if (cancelled) return;
          setCollapsed(new Set());
          setCompleted({ key: request.key, result, error: null });
        })
        .catch((error: unknown) => {
          if (cancelled) return;
          setCompleted((previous) => ({
            key: request.key,
            result: previous?.result ?? null,
            error: errorText(error),
          }));
        });
    }, SEARCH_DEBOUNCE_MS);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [request, rpc]);

  const state = searchState(currentKey, completed);
  if (workspace.status !== "ready")
    return <WorkspaceNote workspace={workspace} />;
  const root = workspace.root;
  const update = (patch: Partial<SearchFormState>) =>
    setForm((current) => ({ ...current, ...patch }));
  const result =
    state.status === "done"
      ? state.result
      : state.status === "searching"
        ? state.previous
        : null;

  return (
    <div
      data-mx-files-search={environmentId}
      className="flex h-full min-h-0 flex-col bg-sidebar text-sm"
    >
      <div className="flex shrink-0 flex-col gap-1.5 border-b border-border-hairline px-2 py-2">
        <div className="flex items-center gap-0.5 rounded-md border border-input bg-background pl-2 pr-0.5 focus-within:ring-2 focus-within:ring-ring">
          <input
            ref={input}
            type="search"
            aria-label="Search in files"
            placeholder="Search in files"
            value={form.query}
            spellCheck={false}
            onChange={(event) => update({ query: event.target.value })}
            onKeyDown={(event) => {
              if (isNonImeKey(event, "Enter")) setRun((value) => value + 1);
              if (isNonImeKey(event, "Escape") && form.query !== "") {
                event.preventDefault();
                update({ query: "" });
              }
            }}
            className="h-7 min-w-0 flex-1 bg-transparent text-xs text-foreground outline-none placeholder:text-muted-foreground"
          />
          <button
            type="button"
            title="Match case"
            aria-pressed={form.caseSensitive}
            className={TOGGLE_CLASS}
            onClick={() => update({ caseSensitive: !form.caseSensitive })}
          >
            <span aria-hidden="true">Aa</span>
            <span className="sr-only">Match case</span>
          </button>
          <button
            type="button"
            title="Match whole word"
            aria-pressed={form.wholeWord}
            className={cn(TOGGLE_CLASS, "underline")}
            onClick={() => update({ wholeWord: !form.wholeWord })}
          >
            <span aria-hidden="true">ab</span>
            <span className="sr-only">Match whole word</span>
          </button>
          <button
            type="button"
            title="Use regular expression"
            aria-pressed={form.regex}
            className={TOGGLE_CLASS}
            onClick={() => update({ regex: !form.regex })}
          >
            <span aria-hidden="true">.*</span>
            <span className="sr-only">Use regular expression</span>
          </button>
          <button
            type="button"
            aria-label="Files to include and exclude"
            title="Files to include and exclude"
            aria-pressed={form.showFilters}
            aria-expanded={form.showFilters}
            className={TOGGLE_CLASS}
            onClick={() => update({ showFilters: !form.showFilters })}
          >
            <Icon name="Filter" aria-hidden="true" className="size-3.5" />
          </button>
        </div>
        {form.showFilters ? (
          <div className="flex flex-col gap-1.5">
            <input
              aria-label="Files to include"
              placeholder="Files to include, such as src/**, *.ts"
              value={form.include}
              spellCheck={false}
              onChange={(event) => update({ include: event.target.value })}
              className={FIELD_CLASS}
            />
            <input
              aria-label="Files to exclude"
              placeholder="Files to exclude, such as *.test.ts, dist"
              value={form.exclude}
              spellCheck={false}
              onChange={(event) => update({ exclude: event.target.value })}
              className={FIELD_CLASS}
            />
            <label className="flex items-center gap-2 px-0.5 text-xs text-muted-foreground">
              <input
                type="checkbox"
                checked={form.includeIgnored}
                onChange={(event) =>
                  update({ includeIgnored: event.target.checked })
                }
              />
              Search ignored files too
            </label>
          </div>
        ) : null}
      </div>
      <SearchStatus state={state} result={result} />
      {result === null || result.files.length === 0 ? null : (
        <ul
          aria-label="Search results"
          className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-2"
        >
          {result.files.map((file) => (
            <ResultFile
              key={file.path}
              environmentId={environmentId}
              root={root}
              file={file}
              collapsed={collapsed.has(file.path)}
              onToggle={() =>
                setCollapsed((current) => {
                  const next = new Set(current);
                  if (next.has(file.path)) next.delete(file.path);
                  else next.add(file.path);
                  return next;
                })
              }
              onOpen={(line, column) =>
                actions.open(environmentId, file.path, line, column)
              }
            />
          ))}
        </ul>
      )}
    </div>
  );
}

function SearchStatus({
  state,
  result,
}: {
  state: SearchState;
  result: SearchResult | null;
}) {
  if (state.status === "idle") {
    return (
      <Note>
        Type to search every file in this workspace. Ignored files are skipped
        unless you ask for them.
      </Note>
    );
  }
  if (state.status === "failed") return <Note>{state.message}</Note>;
  return (
    <div
      role="status"
      aria-live="polite"
      className="flex min-h-6 shrink-0 flex-wrap items-center gap-x-2 px-3 py-1 text-2xs text-muted-foreground"
    >
      {state.status === "searching" && result === null ? (
        <span>Searching…</span>
      ) : result === null ? null : (
        <>
          <span data-mx-files-search-summary>{resultSummary(result)}</span>
          {state.status === "searching" ? <span>· searching…</span> : null}
          <span className="text-subtle-foreground">
            · {ENGINE_LABELS[result.engine]}
          </span>
          {result.error === null ? null : (
            <span className="basis-full text-destructive-text">
              {result.error}
            </span>
          )}
        </>
      )}
    </div>
  );
}

function ResultFile({
  environmentId,
  root,
  file,
  collapsed,
  onToggle,
  onOpen,
}: {
  environmentId: string;
  root: string;
  file: SearchFile;
  collapsed: boolean;
  onToggle(): void;
  onOpen(line: number, column: number): void;
}) {
  const slash = file.path.lastIndexOf("/");
  const hidden = file.total - file.matches.length;
  return (
    <li data-mx-files-result={file.path}>
      <FileContextMenu
        target={{ environmentId, root, path: file.path, directory: false }}
      >
        <button
          type="button"
          aria-expanded={!collapsed}
          title={file.path}
          className="flex h-6 w-full min-w-0 items-center gap-1.5 rounded-md px-1 text-left text-xs outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring"
          onClick={onToggle}
        >
          <Icon
            name={collapsed ? "ChevronRight" : "ChevronDown"}
            aria-hidden="true"
            className="size-3.5 shrink-0 text-muted-foreground"
          />
          <span className="shrink-0 font-medium text-foreground">
            {baseName(file.path)}
          </span>
          {slash === -1 ? null : (
            <span className="truncate text-2xs text-muted-foreground">
              {file.path.slice(0, slash)}
            </span>
          )}
          <span className="ml-auto shrink-0 rounded-full bg-state-hover px-1.5 text-2xs tabular-nums text-muted-foreground">
            {file.total.toLocaleString()}
          </span>
        </button>
      </FileContextMenu>
      {collapsed ? null : (
        <ul>
          {file.matches.map((match) => (
            <li key={`${match.line}:${match.column}`}>
              <button
                type="button"
                className="flex w-full min-w-0 items-baseline gap-2 rounded-md py-0.5 pl-6 pr-1 text-left font-mono text-2xs leading-relaxed outline-none hover:bg-state-hover focus-visible:ring-2 focus-visible:ring-ring"
                onClick={() => onOpen(match.line, match.column)}
              >
                <span className="sr-only">{`${file.path} line ${match.line}: ${match.preview}`}</span>
                <span
                  aria-hidden="true"
                  className="w-8 shrink-0 text-right tabular-nums text-subtle-foreground"
                >
                  {match.line}
                </span>
                <span
                  aria-hidden="true"
                  className="min-w-0 truncate whitespace-pre text-muted-foreground"
                >
                  {highlightSegments(match.preview, match.ranges).map(
                    (segment, index) =>
                      segment.match ? (
                        <mark
                          key={index}
                          className="rounded-sm bg-warning/30 text-foreground"
                        >
                          {segment.text}
                        </mark>
                      ) : (
                        <span key={index}>{segment.text}</span>
                      ),
                  )}
                </span>
              </button>
            </li>
          ))}
          {hidden > 0 ? (
            <li className="py-0.5 pl-6 text-2xs text-muted-foreground">
              {hidden.toLocaleString()}+ more in this file
            </li>
          ) : null}
        </ul>
      )}
    </li>
  );
}
