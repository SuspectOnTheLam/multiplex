import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { useBbNavigate, useComposer } from "@get-bb/plugin-sdk/app";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { isNonImeKey } from "@/lib/ime-keyboard";
import { cn } from "@/lib/utils";
import { ISSUE_MENTION_PROVIDER_ID, type IssueSummary } from "../contract.js";
import { useIssueList, useLinearMutation, useLinearStatus } from "./queries.js";

export const ISSUE_PICKER_POPUP_ID = "link-issue";
const SEARCH_DELAY_MS = 200;

export function IssuePickerPopup() {
  const composer = useComposer();
  const navigate = useBbNavigate();
  const { status } = useLinearStatus();
  const connected = status?.state === "connected";
  const linkThread = useLinearMutation("linkThread");
  const [search, setSearch] = useState("");
  const [query, setQuery] = useState("");
  const [highlighted, setHighlighted] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    const timer = window.setTimeout(() => setQuery(search), SEARCH_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [search]);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const list = useIssueList({
    scope: query.trim().length > 0 ? "all" : "assigned",
    query,
    enabled: connected,
  });
  const issues = list.issues.slice(0, 20);
  const active = Math.min(highlighted, Math.max(issues.length - 1, 0));

  const pick = (issue: IssueSummary) => {
    composer.insert([
      {
        provider: ISSUE_MENTION_PROVIDER_ID,
        id: issue.identifier,
        label: issue.identifier,
      },
      " ",
    ]);
    const scope = composer.scope;
    if (scope.kind === "thread") {
      linkThread
        .mutate({ threadId: scope.threadId, issueId: issue.identifier })
        .catch(() => {});
    }
    composer.experimental_closePopup();
  };

  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      setHighlighted(Math.min(active + 1, issues.length - 1));
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      setHighlighted(Math.max(active - 1, 0));
    } else if (isNonImeKey(event, "Enter")) {
      event.preventDefault();
      const issue = issues[active];
      if (issue !== undefined) pick(issue);
    } else if (isNonImeKey(event, "Escape")) {
      event.preventDefault();
      composer.experimental_closePopup();
    }
  };

  if (status !== null && !connected) {
    return (
      <div className="flex flex-col gap-2 p-3">
        <p className="text-xs text-muted-foreground">
          {status.state === "error"
            ? (status.error ?? "The stored Linear key does not work.")
            : "Connect Linear with a personal API key to link issues."}
        </p>
        <Button
          type="button"
          size="sm"
          onClick={() => {
            composer.experimental_closePopup();
            navigate.experimental_toSettings();
          }}
        >
          Connect Linear
        </Button>
      </div>
    );
  }

  return (
    <div className="flex w-full min-w-0 flex-col gap-1 p-1">
      <Input
        ref={inputRef}
        type="search"
        value={search}
        onChange={(event) => {
          setSearch(event.target.value);
          setHighlighted(0);
        }}
        onKeyDown={onKeyDown}
        placeholder="Search Linear issues"
        aria-label="Search Linear issues"
        role="combobox"
        aria-expanded="true"
        aria-controls="mx-linear-issue-options"
        aria-activedescendant={
          issues[active] === undefined
            ? undefined
            : `mx-linear-issue-${issues[active].id}`
        }
        className="h-8 text-sm"
      />
      <div
        id="mx-linear-issue-options"
        role="listbox"
        aria-label="Linear issues"
        className="max-h-72 overflow-y-auto"
      >
        {list.error !== null ? (
          <p role="alert" className="px-2 py-1.5 text-xs text-destructive-text">
            {list.error}
          </p>
        ) : list.isLoading || status === null ? (
          <p className="px-2 py-1.5 text-xs text-muted-foreground">
            Loading issues…
          </p>
        ) : issues.length === 0 ? (
          <p className="px-2 py-1.5 text-xs text-muted-foreground">
            No issues found
          </p>
        ) : (
          issues.map((issue, index) => (
            <div
              key={issue.id}
              id={`mx-linear-issue-${issue.id}`}
              role="option"
              aria-label={`${issue.identifier} ${issue.title}`}
              aria-selected={index === active}
              tabIndex={-1}
              onMouseEnter={() => setHighlighted(index)}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => pick(issue)}
              className={cn(
                "flex min-w-0 cursor-pointer items-center gap-2 rounded px-2 py-1.5 text-sm",
                index === active ? "bg-state-hover" : null,
              )}
            >
              <span className="shrink-0 font-mono text-xs text-muted-foreground">
                {issue.identifier}
              </span>
              <span className="min-w-0 truncate">{issue.title}</span>
              {issue.state !== null ? (
                <span className="ml-auto shrink-0 text-xs text-muted-foreground">
                  {issue.state.name}
                </span>
              ) : null}
            </div>
          ))
        )}
      </div>
    </div>
  );
}
