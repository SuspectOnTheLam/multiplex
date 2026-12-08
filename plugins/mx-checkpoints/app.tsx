import {
  definePluginApp,
  type ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { TooltipProvider } from "@/components/ui/tooltip";
import {
  forkItem,
  restoreItem,
  rollbackItem,
  showChangesItem,
  useActionData,
  type ActionData,
} from "./app/actions.js";
import { CheckpointsPanel } from "./app/CheckpointsPanel.js";
import { ConfirmOverlay } from "./app/ConfirmOverlay.js";
import { CHECKPOINTS_TAB } from "./app/model.js";
import { TurnFooter } from "./app/TurnFooter.js";

const ACTION_GROUP = "mx-checkpoints";

function CheckpointsTab(props: ExperimentalThreadTabProps) {
  return (
    <TooltipProvider>
      <CheckpointsPanel {...props} />
    </TooltipProvider>
  );
}

function useCheckpointsTabVisible({
  environment,
}: ExperimentalThreadTabProps): boolean {
  return environment !== null;
}

export default definePluginApp((app) => {
  app.slots.experimental_tab({
    ...CHECKPOINTS_TAB,
    title: "Checkpoints",
    icon: "RotateCcw",
    tooltip: "What each turn changed, with restore, fork and spotlight",
    layout: "flush",
    component: CheckpointsTab,
    useVisible: useCheckpointsTabVisible,
  });
  app.slots.experimental_messageMetadata({
    id: "turn-files",
    placement: "actionRow",
    component: TurnFooter,
  });
  app.slots.messageAction<ActionData>({
    id: "show-turn-changes",
    title: "Show this turn's changes",
    icon: "FileDiff",
    experimental_placement: "menu",
    experimental_group: ACTION_GROUP,
    experimental_order: 0,
    experimental_useData: useActionData,
    experimental_item: showChangesItem,
  });
  app.slots.messageAction<ActionData>({
    id: "restore-files",
    title: "Restore files to this turn",
    icon: "RotateCcw",
    experimental_placement: "menu",
    experimental_group: ACTION_GROUP,
    experimental_order: 1,
    experimental_useData: useActionData,
    experimental_item: restoreItem,
  });
  app.slots.messageAction<ActionData>({
    id: "rollback-chat",
    title: "Roll back chat and files to here",
    icon: "ArrowTurnBackward",
    experimental_placement: "menu",
    experimental_group: ACTION_GROUP,
    experimental_order: 2,
    experimental_useData: useActionData,
    experimental_item: rollbackItem,
  });
  app.slots.messageAction<ActionData>({
    id: "fork-workspace-at-turn",
    title: "Fork to new workspace at this turn",
    icon: "Fork",
    experimental_placement: "menu",
    experimental_group: ACTION_GROUP,
    experimental_order: 3,
    experimental_useData: useActionData,
    experimental_item: forkItem,
  });
  app.slots.experimental_appOverlay({
    id: "confirm",
    component: ConfirmOverlay,
  });
  app.commands.register({
    id: "checkpoints",
    title: "Show checkpoints",
    isAvailable: (context) => context.threadId !== null,
    run(context) {
      context.panel.toggleTab({ tab: CHECKPOINTS_TAB });
    },
  });
});
