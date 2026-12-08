import {
  experimental_useAppPanel as useAppPanel,
  type ExperimentalMessageMetadataProps,
} from "@get-bb/plugin-sdk/app";
import { Icon } from "@/components/ui/icon";
import {
  Tooltip,
  TooltipContent,
  TooltipProvider,
  TooltipTrigger,
} from "@/components/ui/tooltip";
import { useCheckpointList } from "./data.js";
import {
  CHECKPOINTS_TAB,
  changeSummary,
  compactCount,
  filesLabel,
  footerTurn,
  statusWord,
  totals,
} from "./model.js";

const TOOLTIP_FILES = 12;

export function TurnFooter({ message }: ExperimentalMessageMetadataProps) {
  const isAssistant = message.role === "assistant";
  const { checkpoints } = useCheckpointList(message.threadId, isAssistant);
  const panel = useAppPanel();
  const checkpoint = isAssistant
    ? footerTurn(checkpoints, message.messageSeq)
    : null;
  if (checkpoint === null || checkpoint.files.length === 0) return null;
  const { additions, deletions } = totals(checkpoint.files);
  const shown = checkpoint.files.slice(0, TOOLTIP_FILES);
  const hidden = checkpoint.files.length - shown.length;
  return (
    <TooltipProvider>
      <Tooltip>
        <TooltipTrigger asChild>
          <button
            type="button"
            data-mx-checkpoints-footer={checkpoint.turn}
            className="inline-flex h-6 items-center gap-1 rounded-md px-1.5 text-xs text-muted-foreground hover:bg-state-hover hover:text-foreground"
            onClick={() => {
              panel.openTab({
                tab: CHECKPOINTS_TAB,
                target: { turn: checkpoint.turn },
              });
            }}
          >
            <Icon name="FileDiff" aria-hidden="true" className="size-3.5" />
            <span className="sr-only">{`Turn ${checkpoint.turn}: ${changeSummary(checkpoint.files)}. Show changes`}</span>
            <span aria-hidden="true">
              {filesLabel(checkpoint.files.length)}
            </span>
            {additions > 0 ? (
              <span aria-hidden="true" className="text-diff-added">
                +{compactCount(additions)}
              </span>
            ) : null}
            {deletions > 0 ? (
              <span aria-hidden="true" className="text-diff-removed">
                -{compactCount(deletions)}
              </span>
            ) : null}
          </button>
        </TooltipTrigger>
        <TooltipContent side="top" align="start" className="max-w-80">
          <div className="flex flex-col gap-0.5 text-xs">
            <span className="font-medium">
              Turn {checkpoint.turn} · {changeSummary(checkpoint.files)}
            </span>
            {shown.map((file) => (
              <span key={file.path} className="truncate">
                {file.path} · {statusWord(file.status)}
              </span>
            ))}
            {hidden > 0 ? <span>and {hidden} more</span> : null}
          </div>
        </TooltipContent>
      </Tooltip>
    </TooltipProvider>
  );
}
