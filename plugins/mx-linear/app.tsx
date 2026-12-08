import {
  definePluginApp,
  experimental_THREAD_INFO_ROW_GROUPS,
} from "@get-bb/plugin-sdk/app";
import { ISSUES_PANEL_PATH } from "./contract.js";
import {
  ISSUE_PICKER_POPUP_ID,
  IssuePickerPopup,
} from "./app/IssuePickerPopup.js";
import { IssuesPage } from "./app/IssuesPage.js";
import { LinearSettingsSection } from "./app/SettingsSection.js";
import {
  LinkedIssueAction,
  LinkedIssueCardRow,
  LinkedIssueInfoRow,
  LinkedIssueSummary,
  useLinkedIssueVisible,
} from "./app/ThreadIssue.js";

export const LINK_ISSUE_COMMAND_ID = "link-issue";

export default definePluginApp((app) => {
  app.slots.navPanel({
    id: "issues",
    title: "Linear",
    icon: "ListTodo",
    path: ISSUES_PANEL_PATH,
    component: IssuesPage,
  });
  app.slots.settingsSection({
    id: "account",
    title: "Linear account",
    description:
      "Connect with a personal API key. OAuth sign-in comes in a later release.",
    component: LinearSettingsSection,
  });
  app.slots.experimental_threadContextItem({
    id: "linear-issue",
    title: "Linear issue",
    group: experimental_THREAD_INFO_ROW_GROUPS.pullRequest,
    order: 20,
    banner: {
      summary: LinkedIssueSummary,
      action: LinkedIssueAction,
      useVisible: useLinkedIssueVisible,
    },
    card: { row: LinkedIssueCardRow },
  });
  app.slots.experimental_threadInfoRow({
    id: "linear-issue",
    group: experimental_THREAD_INFO_ROW_GROUPS.pullRequest,
    order: 20,
    component: LinkedIssueInfoRow,
  });
  app.composer.customize({
    id: "linear",
    experimental_popups: [
      {
        id: ISSUE_PICKER_POPUP_ID,
        label: "Link a Linear issue",
        component: IssuePickerPopup,
      },
    ],
    plusMenu: [
      {
        id: "link-issue",
        label: "Link Linear issue…",
        icon: "ListTodo",
        description:
          "Search your Linear issues and mention one in this message.",
        run: ({ composer }) => {
          composer.experimental_openPopup(ISSUE_PICKER_POPUP_ID);
        },
      },
    ],
  });
  app.composer.experimental_registerCommand({
    id: LINK_ISSUE_COMMAND_ID,
    title: "Link a Linear issue",
    defaultShortcut: { key: "i", mod: true },
    run: ({ composer }) => {
      composer.experimental_openPopup(ISSUE_PICKER_POPUP_ID);
    },
  });
  app.commands.register({
    id: "open-issues",
    title: "Linear: open my issues",
    run: ({ navigate }) => navigate.toPluginPanel(ISSUES_PANEL_PATH),
  });
});
