import { useEffect, useRef, useState } from "react";
import {
  experimental_Diff as Diff,
  experimental_useFixedTabTarget as useFixedTabTarget,
  experimental_useRpcQuery as useRpcQuery,
  type ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { Button } from "@/components/ui/button";
import { Icon } from "@/components/ui/icon";
import {
  checkpointsRpcContract,
  type CheckpointView,
  type FilePatch,
  type RestoreView,
} from "../contract.js";
import {
  forkRequest,
  requestConfirm,
  restoreRequest,
  rollbackRequest,
  spotlightStartRequest,
  undoRequest,
} from "./confirm.js";
import { useCheckpointList, useForkSupport } from "./data.js";
import {
  canForkTurn,
  CHECKPOINTS_TAB,
  compactCount,
  filesLabel,
  relativeTime,
  statusWord,
  totals,
  type ForkSupport,
} from "./model.js";

function SpotlightCard({ environmentId }: { environmentId: string }) {
  const query = useRpcQuery({
    contract: checkpointsRpcContract,
    method: "spotlightStatus",
    input: { environmentId },
  });
  const status = query.data;
  if (status === undefined) return null;
  const session = status.session;
  if (!status.available && session === null) return null;
  return (
    <section
      aria-label="Spotlight"
      className="flex flex-col gap-1.5 border-b border-border px-3 py-2.5"
    >
      <div className="flex items-center gap-2">
        <Icon name="Target" aria-hidden="true" className="size-3.5" />
        <span className="text-sm font-medium">Spotlight</span>
        <span className="ml-auto">
          {session === null ? (
            <Button
              size="sm"
              variant="outline"
              onClick={() => {
                if (status.targetRoot === null) return;
                requestConfirm(
                  spotlightStartRequest({
                    environmentId,
                    targetRoot: status.targetRoot,
                  }),
                );
              }}
            >
              Start spotlight
            </Button>
          ) : (
            <Button
              size="sm"
              variant="outline"
              onClick={() => {
                requestConfirm({
                  title: "Stop spotlight?",
                  description: `The main checkout at ${session.targetRoot} goes back to how it was before spotlight started. Its files right now are saved in a safety checkpoint first.`,
                  confirmLabel: "Stop spotlight",
                  destructive: false,
                  success: "Spotlight stopped. The main checkout is restored.",
                  operation: {
                    method: "spotlightStop",
                    input: { environmentId },
                  },
                });
              }}
            >
              {session.active ? "Stop spotlight" : "Restore main checkout"}
            </Button>
          )}
        </span>
      </div>
      <p className="text-xs text-muted-foreground">
        {session === null
          ? "Try this workspace's changes in the main checkout, kept in sync until you stop."
          : session.error !== null
            ? session.error
            : session.active
              ? `Showing this workspace's changes in ${session.targetRoot}.`
              : `Spotlight is no longer syncing into ${session.targetRoot}. Restore the main checkout to finish.`}
      </p>
    </section>
  );
}

function RestoreBanner({
  threadId,
  restore,
}: {
  threadId: string;
  restore: RestoreView;
}) {
  return (
    <div className="flex items-center gap-2 border-b border-border px-3 py-2 text-xs">
      <Icon name="RotateCcw" aria-hidden="true" className="size-3.5" />
      <span className="min-w-0 flex-1 truncate">
        Last restore saved "{restore.label}"
      </span>
      <Button
        size="sm"
        variant="ghost"
        onClick={() => {
          requestConfirm(
            undoRequest({
              threadId,
              restoreId: restore.id,
              label: restore.label,
            }),
          );
        }}
      >
        Undo restore
      </Button>
    </div>
  );
}

function FileDiff({ file }: { file: FilePatch }) {
  return (
    <div className="flex flex-col gap-1">
      <div className="flex items-center gap-2 text-xs">
        <span className="min-w-0 flex-1 truncate font-mono">{file.path}</span>
        <span className="text-muted-foreground">{statusWord(file.status)}</span>
      </div>
      {file.patch !== null ? (
        <Diff patch={file.patch} path={file.path} overflow="wrap" />
      ) : (
        <p className="text-xs text-muted-foreground">
          {file.binary
            ? "Binary file, no preview."
            : file.tooLarge
              ? "Too large to show here."
              : "No text changes."}
        </p>
      )}
    </div>
  );
}

function TurnDiff({ threadId, turn }: { threadId: string; turn: number }) {
  const query = useRpcQuery({
    contract: checkpointsRpcContract,
    method: "turnDiff",
    input: { threadId, turn },
  });
  if (query.error !== null && query.data === undefined) {
    return (
      <p className="text-xs text-muted-foreground">
        Could not load this turn's changes: {query.error.message}
      </p>
    );
  }
  if (query.data === undefined) {
    return <p className="text-xs text-muted-foreground">Loading changes…</p>;
  }
  return (
    <div className="flex flex-col gap-3" data-mx-checkpoints-diff={turn}>
      {query.data.files.map((file) => (
        <FileDiff key={file.path} file={file} />
      ))}
      {query.data.truncated ? (
        <p className="text-xs text-muted-foreground">
          Some files are left out because the change is large.
        </p>
      ) : null}
    </div>
  );
}

function turnState(checkpoint: CheckpointView, now: number): string {
  if (checkpoint.status === "running") return "Working…";
  if (checkpoint.error !== null) return "No checkpoint";
  return relativeTime(checkpoint.completedAt ?? checkpoint.createdAt, now);
}

function TurnRow({
  checkpoint,
  expanded,
  forkable,
  onToggle,
  now,
}: {
  checkpoint: CheckpointView;
  expanded: boolean;
  forkable: boolean;
  onToggle(): void;
  now: number;
}) {
  const ref = useRef<HTMLLIElement>(null);
  const { additions, deletions } = totals(checkpoint.files);
  const sourceSeqEnd = checkpoint.footerSeq ?? checkpoint.endSeq;
  const { threadId, turn } = checkpoint;
  useEffect(() => {
    if (expanded) ref.current?.scrollIntoView?.({ block: "nearest" });
  }, [expanded]);
  return (
    <li
      ref={ref}
      className="border-b border-border"
      data-mx-checkpoint-turn={turn}
    >
      <button
        type="button"
        aria-expanded={expanded}
        onClick={onToggle}
        className="flex w-full items-center gap-2 px-3 py-2 text-left hover:bg-state-hover"
      >
        <span className="text-sm font-medium">Turn {turn}</span>
        <span className="text-xs text-muted-foreground">
          {turnState(checkpoint, now)}
        </span>
        <span className="ml-auto flex items-center gap-1.5 text-xs">
          <span className="text-muted-foreground">
            {filesLabel(checkpoint.files.length)}
          </span>
          {additions > 0 ? (
            <span className="text-diff-added">+{compactCount(additions)}</span>
          ) : null}
          {deletions > 0 ? (
            <span className="text-diff-removed">
              -{compactCount(deletions)}
            </span>
          ) : null}
        </span>
      </button>
      {expanded ? (
        <div className="flex flex-col gap-3 px-3 pb-3">
          {checkpoint.error !== null ? (
            <p className="text-xs text-muted-foreground">{checkpoint.error}</p>
          ) : null}
          <div className="flex flex-wrap gap-1.5">
            <Button
              size="sm"
              variant="outline"
              disabled={!checkpoint.hasEnd}
              onClick={() => {
                requestConfirm(
                  restoreRequest({ threadId, turn, point: "end" }),
                );
              }}
            >
              Restore to after turn {turn}
            </Button>
            <Button
              size="sm"
              variant="ghost"
              disabled={checkpoint.status === "running"}
              onClick={() => {
                requestConfirm(
                  restoreRequest({ threadId, turn, point: "start" }),
                );
              }}
            >
              Restore to before turn {turn}
            </Button>
            {forkable && sourceSeqEnd !== null && checkpoint.hasEnd ? (
              <>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    requestConfirm(
                      rollbackRequest({ threadId, turn, sourceSeqEnd }),
                    );
                  }}
                >
                  Roll back chat
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => {
                    requestConfirm(
                      forkRequest({ threadId, turn, sourceSeqEnd }),
                    );
                  }}
                >
                  Fork to new workspace
                </Button>
              </>
            ) : null}
          </div>
          {checkpoint.hasEnd && checkpoint.files.length > 0 ? (
            <TurnDiff threadId={threadId} turn={turn} />
          ) : checkpoint.status === "running" ? null : (
            <p className="text-xs text-muted-foreground">
              This turn did not change any files.
            </p>
          )}
        </div>
      ) : null}
    </li>
  );
}

function TurnList({
  checkpoints,
  targetTurn,
  fork,
}: {
  checkpoints: readonly CheckpointView[];
  targetTurn: number | null;
  fork: ForkSupport;
}) {
  const [expanded, setExpanded] = useState<ReadonlySet<number>>(
    () => new Set(targetTurn === null ? [] : [targetTurn]),
  );
  const [now] = useState(() => Date.now());
  const turns = [...checkpoints].reverse();
  return (
    <ul aria-label="Checkpoints by turn">
      {turns.map((checkpoint) => (
        <TurnRow
          key={checkpoint.turn}
          checkpoint={checkpoint}
          now={now}
          expanded={expanded.has(checkpoint.turn)}
          forkable={canForkTurn(checkpoints, checkpoint.turn, fork)}
          onToggle={() => {
            setExpanded((current) => {
              const next = new Set(current);
              if (next.has(checkpoint.turn)) next.delete(checkpoint.turn);
              else next.add(checkpoint.turn);
              return next;
            });
          }}
        />
      ))}
    </ul>
  );
}

export function CheckpointsPanel({
  threadId,
  environment,
}: ExperimentalThreadTabProps) {
  const { checkpoints, restores, isLoading } = useCheckpointList(threadId);
  const fork = useForkSupport(threadId);
  const target = useFixedTabTarget(CHECKPOINTS_TAB);
  const latestRestore = restores[0] ?? null;
  return (
    <div
      className="flex h-full flex-col overflow-y-auto"
      data-mx-checkpoints-panel=""
    >
      {environment !== null ? (
        <SpotlightCard environmentId={environment.id} />
      ) : null}
      {latestRestore !== null ? (
        <RestoreBanner threadId={threadId} restore={latestRestore} />
      ) : null}
      {checkpoints.length === 0 ? (
        <p className="px-3 py-4 text-sm text-muted-foreground">
          {isLoading
            ? "Loading checkpoints…"
            : "No checkpoints yet. Each turn of this chat saves the workspace's files before and after it runs."}
        </p>
      ) : (
        <TurnList
          key={target?.sequence ?? "none"}
          checkpoints={checkpoints}
          targetTurn={target?.target.turn ?? null}
          fork={fork}
        />
      )}
    </div>
  );
}
