import { useEffect, useState } from "react";
import {
  Markdown,
  ThreadTitle,
  useBbContext,
  useBbNavigate,
  type PluginNavPanelProps,
} from "@get-bb/plugin-sdk/app";
import { Button } from "@/components/ui/button";
import { EmptyState } from "@/components/ui/empty-state";
import { Icon } from "@/components/ui/icon";
import { Input } from "@/components/ui/input";
import { cn } from "@/lib/utils";
import {
  ISSUE_MENTION_PROVIDER_ID,
  ISSUES_PANEL_PATH,
  type IssueScope,
  type IssueSummary,
} from "../contract.js";
import {
  useIssueDetail,
  useIssueLinks,
  useIssueList,
  useLinearStatus,
} from "./queries.js";
import { StartWorkspaceForm } from "./StartWorkspaceForm.js";

const SEARCH_DELAY_MS = 250;

const SCOPES: readonly { id: IssueScope; label: string }[] = [
  { id: "assigned", label: "Assigned" },
  { id: "active", label: "In progress" },
  { id: "all", label: "All" },
];

export function selectedIdentifier(subPath: string): string | null {
  const first = subPath.split("/")[0] ?? "";
  if (first.length === 0) return null;
  try {
    return decodeURIComponent(first);
  } catch {
    return null;
  }
}

function useDebounced(value: string): string {
  const [debounced, setDebounced] = useState(value);
  useEffect(() => {
    const timer = window.setTimeout(() => setDebounced(value), SEARCH_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [value]);
  return debounced;
}

function StateDot({ issue }: { issue: IssueSummary }) {
  return (
    <span
      aria-hidden="true"
      className="inline-block size-2 shrink-0 rounded-full bg-muted-foreground"
      style={
        issue.state?.color ? { backgroundColor: issue.state.color } : undefined
      }
    />
  );
}

function IssueRow({
  issue,
  selected,
  linked,
  onSelect,
}: {
  issue: IssueSummary;
  selected: boolean;
  linked: boolean;
  onSelect(): void;
}) {
  return (
    <li>
      <button
        type="button"
        aria-current={selected ? "true" : undefined}
        onClick={onSelect}
        className={cn(
          "flex w-full min-w-0 flex-col gap-0.5 rounded-md px-2 py-1.5 text-left hover:bg-state-hover focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring",
          selected ? "bg-state-active" : null,
        )}
      >
        <span className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
          <StateDot issue={issue} />
          <span className="shrink-0 font-mono">{issue.identifier}</span>
          <span className="min-w-0 truncate">{issue.state?.name ?? ""}</span>
          {linked ? (
            <Icon
              name="FolderGit"
              aria-label="Has a workspace"
              className="ml-auto size-3.5 shrink-0"
            />
          ) : null}
        </span>
        <span className="min-w-0 truncate text-sm text-foreground">
          {issue.title}
        </span>
      </button>
    </li>
  );
}

function NotConnected({ message }: { message: string }) {
  const navigate = useBbNavigate();
  return (
    <div className="flex h-full flex-col items-center justify-center gap-3 p-6">
      <EmptyState icon="ListTodo" message={message} />
      <Button
        type="button"
        size="sm"
        onClick={() => navigate.experimental_toSettings()}
      >
        Connect Linear
      </Button>
    </div>
  );
}

function IssueDetailView({
  identifier,
  links,
}: {
  identifier: string;
  links: Readonly<Record<string, readonly string[]>>;
}) {
  const navigate = useBbNavigate();
  const context = useBbContext();
  const query = useIssueDetail(identifier);
  const [starting, setStarting] = useState(false);
  if (query.data === undefined) {
    return (
      <div className="p-6">
        <EmptyState
          icon={query.error === null ? "Loading" : "AlertCircle"}
          message={query.error?.message ?? "Loading issue…"}
        />
      </div>
    );
  }
  const { issue, prompt, workspaceTitle } = query.data;
  const linkedThreadIds = links[issue.id] ?? [];
  const draftInChat = () => {
    navigate.toCompose({
      ...(context.projectId === null ? {} : { projectId: context.projectId }),
      initialPrompt: [
        "Work on ",
        {
          provider: ISSUE_MENTION_PROVIDER_ID,
          id: issue.identifier,
          label: issue.identifier,
        },
        `: ${issue.title}\n\nIssue link: ${issue.url}`,
      ],
      focusPrompt: true,
    });
  };
  return (
    <article className="mx-auto flex max-w-3xl flex-col gap-4 p-6">
      <header className="flex flex-col gap-1">
        <span className="flex items-center gap-2 text-xs text-muted-foreground">
          <StateDot issue={issue} />
          <span className="font-mono">{issue.identifier}</span>
          {issue.state !== null ? <span>{issue.state.name}</span> : null}
          {issue.team !== null ? <span>· {issue.team.name}</span> : null}
          {issue.assignee !== null ? <span>· {issue.assignee}</span> : null}
        </span>
        <h1 className="text-base font-semibold text-foreground">
          {issue.title}
        </h1>
        {issue.labels.length > 0 || issue.project !== null ? (
          <span className="flex flex-wrap gap-1 text-xs text-muted-foreground">
            {issue.project !== null ? (
              <span className="rounded border border-border px-1.5">
                {issue.project}
              </span>
            ) : null}
            {issue.labels.map((label) => (
              <span key={label} className="rounded border border-border px-1.5">
                {label}
              </span>
            ))}
          </span>
        ) : null}
      </header>
      <div className="flex flex-wrap items-center gap-2">
        <Button
          type="button"
          size="sm"
          onClick={() => setStarting(true)}
          disabled={starting}
        >
          <Icon name="FolderGit" />
          Start workspace
        </Button>
        <Button type="button" size="sm" variant="outline" onClick={draftInChat}>
          <Icon name="MessageSquarePlus" />
          Draft in new chat
        </Button>
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={() => {
            if (!navigate.openUrl(issue.url)) {
              window.open(issue.url, "_blank", "noopener,noreferrer");
            }
          }}
        >
          <Icon name="ExternalLink" />
          Open in Linear
        </Button>
      </div>
      {starting ? (
        <StartWorkspaceForm
          key={issue.id}
          identifier={issue.identifier}
          workspaceTitle={workspaceTitle}
          initialPrompt={prompt}
          onCancel={() => setStarting(false)}
        />
      ) : null}
      {linkedThreadIds.length > 0 ? (
        <section
          aria-label="Workspaces for this issue"
          className="flex flex-col gap-1"
        >
          <h2 className="text-xs font-medium text-muted-foreground">
            Workspaces
          </h2>
          <ul className="flex flex-col">
            {linkedThreadIds.map((threadId) => (
              <li key={threadId}>
                <button
                  type="button"
                  className="flex w-full min-w-0 items-center gap-2 rounded-md px-2 py-1 text-left text-sm hover:bg-state-hover"
                  onClick={() => navigate.toThread(threadId)}
                >
                  <Icon name="MessageSquare" className="size-3.5 shrink-0" />
                  <span className="min-w-0 truncate">
                    <ThreadTitle threadId={threadId} />
                  </span>
                </button>
              </li>
            ))}
          </ul>
        </section>
      ) : null}
      <section aria-label="Description" className="text-sm">
        {issue.description !== null && issue.description.trim() !== "" ? (
          <Markdown content={issue.description} />
        ) : (
          <p className="text-xs text-muted-foreground">No description.</p>
        )}
      </section>
      {issue.comments.length > 0 ? (
        <section aria-label="Comments" className="flex flex-col gap-3">
          <h2 className="text-xs font-medium text-muted-foreground">
            Comments
          </h2>
          {issue.comments.map((comment) => (
            <div
              key={`${comment.createdAt}-${comment.author ?? ""}`}
              className="flex flex-col gap-1 border-l border-border pl-3"
            >
              <span className="text-xs text-muted-foreground">
                {comment.author ?? "Someone"}
              </span>
              <div className="text-sm">
                <Markdown content={comment.body} />
              </div>
            </div>
          ))}
        </section>
      ) : null}
    </article>
  );
}

export function IssuesPage({ subPath }: PluginNavPanelProps) {
  const navigate = useBbNavigate();
  const { status, isLoading: statusLoading } = useLinearStatus();
  const connected = status?.state === "connected";
  const [scope, setScope] = useState<IssueScope>("assigned");
  const [search, setSearch] = useState("");
  const query = useDebounced(search);
  const list = useIssueList({ scope, query, enabled: connected });
  const links = useIssueLinks(connected);
  const selected = selectedIdentifier(subPath);

  if (status === null) {
    return (
      <div className="p-6">
        <EmptyState
          icon="Loading"
          message={
            statusLoading ? "Checking Linear…" : "Linear is unavailable."
          }
        />
      </div>
    );
  }
  if (status.state === "disconnected") {
    return (
      <NotConnected message="Connect Linear with a personal API key to see your issues." />
    );
  }
  if (status.state === "error") {
    return (
      <NotConnected
        message={status.error ?? "The stored Linear key does not work."}
      />
    );
  }

  const select = (identifier: string) =>
    navigate.toPluginPanel(ISSUES_PANEL_PATH, { subPath: identifier });
  return (
    <div className="flex h-full min-h-0">
      <aside
        aria-label="Linear issues"
        className="flex w-80 shrink-0 flex-col border-r border-border"
      >
        <div className="flex flex-col gap-2 border-b border-border p-2">
          <div role="group" aria-label="Which issues" className="flex gap-1">
            {SCOPES.map((entry) => (
              <Button
                key={entry.id}
                type="button"
                size="sm"
                variant="ghost"
                aria-pressed={scope === entry.id}
                onClick={() => setScope(entry.id)}
              >
                {entry.label}
              </Button>
            ))}
            <Button
              type="button"
              size="sm"
              variant="ghost"
              aria-label="Refresh"
              className="ml-auto"
              disabled={list.isFetching}
              onClick={() => void list.refetch()}
            >
              <Icon name="ArrowReloadHorizontal" />
            </Button>
          </div>
          <Input
            type="search"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            placeholder="Search issues or type ENG-123"
            aria-label="Search issues"
            className="h-8 text-sm"
          />
        </div>
        <div className="min-h-0 flex-1 overflow-y-auto p-1">
          {list.error !== null ? (
            <p role="alert" className="p-2 text-xs text-destructive-text">
              {list.error}
            </p>
          ) : list.isLoading ? (
            <p className="p-2 text-xs text-muted-foreground">Loading issues…</p>
          ) : list.issues.length === 0 ? (
            <p className="p-2 text-xs text-muted-foreground">
              No issues found.
            </p>
          ) : (
            <ul className="flex flex-col gap-0.5">
              {list.issues.map((issue) => (
                <IssueRow
                  key={issue.id}
                  issue={issue}
                  selected={issue.identifier === selected}
                  linked={(links[issue.id]?.length ?? 0) > 0}
                  onSelect={() => select(issue.identifier)}
                />
              ))}
            </ul>
          )}
        </div>
      </aside>
      <main className="min-w-0 flex-1 overflow-y-auto">
        {selected === null ? (
          <div className="p-6">
            <EmptyState
              icon="ListTodo"
              message="Pick an issue to read it and start a workspace."
            />
          </div>
        ) : (
          <IssueDetailView key={selected} identifier={selected} links={links} />
        )}
      </main>
    </div>
  );
}
