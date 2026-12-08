import {
  definePluginApp,
  useSettings,
  type ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { ArtifactsPanel } from "./app/artifacts/ArtifactsPanel.js";
import { SearchPanel } from "./app/search/SearchPanel.js";
import {
  ARTIFACTS_TAB_REFERENCE,
  FILES_TAB_REFERENCE,
  SEARCH_COMMAND_ID,
  SEARCH_TAB_REFERENCE,
  selectedSearchText,
} from "./app/tabs.js";
import { FilesPanel } from "./app/tree/FilesPanel.js";
import { SHOW_ARTIFACTS_SETTING, SHOW_FILES_SETTING } from "./settings.js";

function useHasWorkspace({ environment }: ExperimentalThreadTabProps): boolean {
  return environment !== null;
}

function useFilesTabVisible({
  environment,
}: ExperimentalThreadTabProps): boolean {
  const { values } = useSettings();
  return environment !== null && values?.[SHOW_FILES_SETTING] !== false;
}

function useArtifactsTabVisible(_props: ExperimentalThreadTabProps): boolean {
  const { values } = useSettings();
  return values?.[SHOW_ARTIFACTS_SETTING] !== false;
}

function currentSelection(): string | null {
  return selectedSearchText(globalThis.getSelection?.()?.toString());
}

export default definePluginApp((app) => {
  app.slots.experimental_tab({
    ...SEARCH_TAB_REFERENCE,
    title: "Search",
    icon: "Search",
    tooltip: "Search the contents of every file in this workspace",
    layout: "flush",
    component: SearchPanel,
    useVisible: useHasWorkspace,
  });
  app.slots.experimental_tab({
    ...FILES_TAB_REFERENCE,
    title: "All files",
    icon: "Folder",
    tooltip: "Every file in this workspace, with changes marked",
    layout: "flush",
    component: FilesPanel,
    useVisible: useFilesTabVisible,
  });
  app.slots.experimental_tab({
    ...ARTIFACTS_TAB_REFERENCE,
    title: "Artifacts",
    icon: "Layers",
    tooltip: "Files this workspace's chats produced",
    layout: "flush",
    component: ArtifactsPanel,
    useVisible: useArtifactsTabVisible,
  });
  app.commands.register({
    id: SEARCH_COMMAND_ID,
    title: "Search in files",
    defaultShortcut: { key: "f", mod: true, shift: true },
    isAvailable: (context) => context.threadId !== null,
    run(context) {
      context.panel.openTab({
        tab: SEARCH_TAB_REFERENCE,
        target: { query: currentSelection() },
      });
    },
  });
  app.commands.register({
    id: "all-files",
    title: "Show all files",
    isAvailable: (context) => context.threadId !== null,
    run(context) {
      context.panel.openTab({ tab: FILES_TAB_REFERENCE });
    },
  });
  app.commands.register({
    id: "artifacts",
    title: "Show artifacts",
    isAvailable: (context) => context.threadId !== null,
    run(context) {
      context.panel.openTab({ tab: ARTIFACTS_TAB_REFERENCE });
    },
  });
});
