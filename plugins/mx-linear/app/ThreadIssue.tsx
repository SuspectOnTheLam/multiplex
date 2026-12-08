import { type MouseEvent } from "react";
import { toast } from "sonner";
import {
  experimental_copyToClipboard as copyToClipboard,
  experimental_DetailRow as DetailRow,
  experimental_ThreadContextCardRow as ThreadContextCardRow,
  useBbNavigate,
  type ExperimentalThreadContextCardProps,
  type ExperimentalThreadContextSegmentInput,
  type ExperimentalThreadContextSegmentProps,
  type ExperimentalThreadInfoProps,
} from "@get-bb/plugin-sdk/app";
import { CONTEXT_CARD_SEGMENT_CLASS } from "@/components/ui/chrome-style-tokens";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Icon } from "@/components/ui/icon";
import { cn } from "@/lib/utils";
import type { LinkBackResult, ThreadLink } from "../contract.js";
import { useLinearMutation, useThreadIssue } from "./queries.js";

function describeLinkBack(result: LinkBackResult): string {
  if (result.pullRequest === "off") {
    return "Linking back is turned off in the Linear plugin's settings.";
  }
  const parts: string[] = [];
  if (result.branch === "posted") parts.push("posted the branch");
  if (result.pullRequest === "posted") parts.push("linked the pull request");
  if (parts.length > 0) return `Linear: ${parts.join(" and ")}.`;
  if (result.pullRequest === "already") {
    return "The pull request is already linked on the issue.";
  }
  return "No pull request yet; it is linked when one opens.";
}

function useOpenIssue(url: string): () => void {
  const navigate = useBbNavigate();
  return () => {
    if (!navigate.openUrl(url)) {
      window.open(url, "_blank", "noopener,noreferrer");
    }
  };
}

function IssueMenu({ link }: { link: ThreadLink }) {
  const open = useOpenIssue(link.issue.url);
  const linkBack = useLinearMutation("linkBack");
  const unlink = useLinearMutation("unlinkThread");
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type="button"
          aria-label="Linear issue actions"
          className="inline-flex size-5 items-center justify-center rounded text-muted-foreground hover:bg-state-hover hover:text-foreground"
        >
          <Icon name="MoreHorizontal" className="size-3.5" />
        </button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" mobileTitle={link.issue.identifier}>
        <DropdownMenuItem textValue="Open in Linear" onSelect={open}>
          <Icon name="ExternalLink" />
          Open in Linear
        </DropdownMenuItem>
        <DropdownMenuItem
          textValue="Copy link"
          onSelect={() => void copyToClipboard({ text: link.issue.url })}
        >
          <Icon name="Link" />
          Copy link
        </DropdownMenuItem>
        <DropdownMenuItem
          textValue="Link pull request to issue"
          disabled={linkBack.isPending}
          onSelect={() => {
            linkBack.mutate({ threadId: link.threadId }).then(
              (result) => toast(describeLinkBack(result)),
              (error: unknown) =>
                toast.error(
                  error instanceof Error ? error.message : String(error),
                ),
            );
          }}
        >
          <Icon name="GitPullRequestArrow" />
          Link pull request to issue
        </DropdownMenuItem>
        <DropdownMenuSeparator />
        <DropdownMenuItem
          textValue="Unlink issue"
          disabled={unlink.isPending}
          onSelect={() => {
            unlink
              .mutate({ threadId: link.threadId })
              .catch((error: unknown) =>
                toast.error(
                  error instanceof Error ? error.message : String(error),
                ),
              );
          }}
        >
          <Icon name="X" />
          Unlink issue
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function useLinkedIssueVisible({
  threadId,
}: ExperimentalThreadContextSegmentInput): boolean {
  return useThreadIssue(threadId) !== null;
}

export function LinkedIssueSummary({
  threadId,
  segments,
}: ExperimentalThreadContextSegmentProps) {
  const link = useThreadIssue(threadId);
  const navigate = useBbNavigate();
  if (link === null) return null;
  const onClick = (event: MouseEvent<HTMLAnchorElement>) => {
    if (event.defaultPrevented || event.button !== 0) return;
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) {
      return;
    }
    if (navigate.openUrl(link.issue.url)) event.preventDefault();
  };
  const alone = segments.length <= 2;
  return (
    <a
      href={link.issue.url}
      target="_blank"
      rel="noopener noreferrer"
      onClick={onClick}
      title={`${link.issue.identifier}: ${link.issue.title}`}
      aria-label={`Linear issue ${link.issue.identifier}: ${link.issue.title}`}
      className={cn(
        "flex min-w-0 items-center gap-1.5 overflow-hidden text-xs text-muted-foreground no-underline transition-colors hover:bg-state-hover hover:text-foreground focus-visible:outline-none focus-visible:ring-1 focus-visible:ring-ring",
        CONTEXT_CARD_SEGMENT_CLASS,
      )}
    >
      <Icon name="ListTodo" className="size-3.5 shrink-0" />
      <span className="shrink-0 font-mono">{link.issue.identifier}</span>
      {alone ? (
        <span className="min-w-0 truncate">{link.issue.title}</span>
      ) : null}
    </a>
  );
}

export function LinkedIssueAction({
  threadId,
}: ExperimentalThreadContextSegmentProps) {
  const link = useThreadIssue(threadId);
  return link === null ? null : <IssueMenu link={link} />;
}

function CardRow({ link }: { link: ThreadLink }) {
  const open = useOpenIssue(link.issue.url);
  return (
    <ThreadContextCardRow
      icon="ListTodo"
      label={
        <span className="flex min-w-0 items-center gap-1.5">
          <span className="shrink-0 font-mono">{link.issue.identifier}</span>
          <span className="min-w-0 truncate">{link.issue.title}</span>
        </span>
      }
      title={`${link.issue.identifier}: ${link.issue.title}`}
      onClick={open}
      action={<IssueMenu link={link} />}
    />
  );
}

export function LinkedIssueCardRow({
  threadId,
}: ExperimentalThreadContextCardProps) {
  const link = useThreadIssue(threadId);
  return link === null ? null : <CardRow link={link} />;
}

export function LinkedIssueInfoRow({ threadId }: ExperimentalThreadInfoProps) {
  const link = useThreadIssue(threadId);
  const open = useOpenIssue(link?.issue.url ?? "");
  if (link === null) return null;
  return (
    <DetailRow icon="ListTodo" label="Linear issue">
      <span className="flex min-w-0 items-center gap-2">
        <button
          type="button"
          onClick={open}
          className="flex min-w-0 items-center gap-1.5 text-xs text-foreground hover:opacity-80"
        >
          <span className="shrink-0 font-mono">{link.issue.identifier}</span>
          <span className="min-w-0 truncate">{link.issue.title}</span>
        </button>
        <IssueMenu link={link} />
      </span>
    </DetailRow>
  );
}
