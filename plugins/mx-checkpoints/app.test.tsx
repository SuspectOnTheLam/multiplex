// @vitest-environment jsdom
import {
  act,
  cleanup,
  fireEvent,
  screen,
  waitFor,
} from "@testing-library/react";
import type { ComponentType } from "react";
import { afterEach, describe, expect, it } from "vitest";
import { loadPluginApp, renderSlot } from "@get-bb/plugin-sdk/testing/app";
import {
  experimental_makeActionContext as makeActionContext,
  makeThreadResponse,
} from "@get-bb/plugin-sdk/testing";
import type {
  ExperimentalMessageActionItemInput,
  ExperimentalThreadState,
  PluginProvidersState,
  ExperimentalMessageMetadataProps,
  ExperimentalThreadTabProps,
  ThreadChatMessageReference,
} from "@get-bb/plugin-sdk/app";
import type { CheckpointView, SpotlightStatus } from "./contract.js";
import { checkpointsRpcContract } from "./contract.js";
import { clearConfirm, currentConfirm } from "./app/confirm.js";
import type { ActionData } from "./app/actions.js";
import {
  actionTurn,
  canForkTurn,
  footerTurn,
  turnForSeq,
  type ForkSupport,
} from "./app/model.js";

const app = await loadPluginApp(() => import("./app"));

afterEach(() => {
  cleanup();
  clearConfirm();
});

function checkpoint(overrides: Partial<CheckpointView>): CheckpointView {
  return {
    threadId: "thr_1",
    turn: 1,
    status: "done",
    environmentId: "env-1",
    hasStart: true,
    hasEnd: true,
    startSeq: 10,
    endSeq: 20,
    footerSeq: 19,
    files: [],
    error: null,
    createdAt: 0,
    completedAt: 0,
    ...overrides,
  };
}

const checkpoints: CheckpointView[] = [
  checkpoint({
    turn: 1,
    files: [
      { path: "README.md", status: "modified", additions: 2, deletions: 1 },
      { path: "src/new.ts", status: "added", additions: 10, deletions: 0 },
    ],
  }),
  checkpoint({
    turn: 2,
    startSeq: 20,
    endSeq: 40,
    footerSeq: 38,
    files: [
      { path: "src/new.ts", status: "deleted", additions: 0, deletions: 10 },
    ],
  }),
  checkpoint({
    turn: 3,
    status: "running",
    hasEnd: false,
    startSeq: 40,
    endSeq: null,
    footerSeq: null,
  }),
];

const noSpotlight: SpotlightStatus = {
  available: false,
  reason:
    "Spotlight works for workspaces that are git worktrees of a main checkout.",
  targetRoot: null,
  session: null,
};

type Provider = PluginProvidersState["providers"][number];

function provider(fork: ForkSupport): Provider {
  return {
    id: "agent",
    pluginId: "agent",
    displayName: "Agent",
    logoUrl: null,
    available: true,
    maintenance: { health: false, usage: false, installation: false },
    capabilities: {
      supportsThreadArchive: false,
      supportsThreadRename: false,
      supportsServiceTier: false,
      supportsNativeUserQuestion: false,
      supportsFork: fork.fork,
      supportsSessionRewind: fork.rewind,
      modelCatalogScope: "workspace",
      permissionModes: ["full"],
    },
    composerActions: [],
    completedTurnDisplay: "collapse",
  } as Provider;
}

function forkEnv(fork: ForkSupport) {
  const threads: Record<string, ExperimentalThreadState> = {
    thr_1: {
      status: "ready",
      thread: makeThreadResponse({
        id: "thr_1",
        providerId: "agent",
      }) as unknown as NonNullable<ExperimentalThreadState["thread"]>,
    },
  };
  return { providers: { providers: [provider(fork)] }, threads };
}

const FULL_FORK: ForkSupport = { fork: true, rewind: true };

function listRpc() {
  return { checkpoints, restores: [] };
}

function message(
  overrides: Partial<ThreadChatMessageReference> = {},
): ThreadChatMessageReference {
  return {
    id: "m1",
    threadId: "thr_1",
    role: "assistant",
    text: "Done.",
    sourceSeqEnd: 19,
    experimental_messageSeq: 19,
    experimental_settled: true,
    experimental_attachments: [],
    experimental_imageUrls: [],
    ...overrides,
  };
}

function itemInput(
  overrides: Partial<ThreadChatMessageReference> = {},
  fork: ForkSupport = FULL_FORK,
  list: readonly CheckpointView[] = checkpoints,
): ExperimentalMessageActionItemInput<ActionData> & {
  calls: ReturnType<typeof makeActionContext>["calls"];
} {
  const context = makeActionContext();
  return {
    ...context,
    message: message(overrides),
    requestEdit: null,
    data: { checkpoints: list, fork },
  };
}

describe("registrations", () => {
  it("registers the Checkpoints tab, turn footer, message actions, confirm overlay and command", () => {
    expect(app.tabs.map((entry) => [entry.id, entry.title])).toEqual([
      ["checkpoints", "Checkpoints"],
    ]);
    expect(
      app.messageMetadata.map((entry) => [entry.id, entry.placement]),
    ).toEqual([["turn-files", "actionRow"]]);
    expect(app.messageActions.map((entry) => entry.id)).toEqual([
      "show-turn-changes",
      "restore-files",
      "rollback-chat",
      "fork-workspace-at-turn",
    ]);
    expect(app.appOverlays.map((entry) => entry.id)).toEqual(["confirm"]);
    expect(app.commands.map((entry) => entry.id)).toEqual(["checkpoints"]);
  });
});

describe("turn mapping", () => {
  it("maps a message to the turn whose sequence range holds it", () => {
    expect(turnForSeq(checkpoints, 15)?.turn).toBe(1);
    expect(turnForSeq(checkpoints, 30)?.turn).toBe(2);
    expect(turnForSeq(checkpoints, 41)?.turn).toBe(3);
    expect(turnForSeq(checkpoints, 5)).toBeNull();
  });

  it("puts the footer only on the last reply of a finished turn", () => {
    expect(footerTurn(checkpoints, 19)?.turn).toBe(1);
    expect(footerTurn(checkpoints, 15)).toBeNull();
    expect(footerTurn(checkpoints, 41)).toBeNull();
    expect(actionTurn(checkpoints, 38)?.turn).toBe(2);
    expect(actionTurn(checkpoints, 41)).toBeNull();
  });
});

describe("turn footer", () => {
  const footer = app.messageMetadata[0];
  if (footer === undefined) throw new Error("missing footer");
  const props = (messageSeq: number): ExperimentalMessageMetadataProps => ({
    message: {
      id: "m1",
      threadId: "thr_1",
      role: "assistant",
      messageSeq,
      createdAt: 0,
      turnId: null,
    },
  });

  it("shows the files a turn changed and opens the turn in the Checkpoints tab", async () => {
    const view = renderSlot(footer, props(19), {
      pluginId: "mx-checkpoints",
      experimental_rpcContract: checkpointsRpcContract,
      rpc: { list: listRpc },
      experimental_panel: { openTab: () => true },
    });
    const chip = await screen.findByRole("button", {
      name: "Turn 1: 2 files changed, 12 added, 1 removed. Show changes",
    });
    expect(chip.getAttribute("aria-label")).toBeNull();
    expect(
      [...chip.querySelectorAll('[aria-hidden="true"]')]
        .map((node) => node.textContent)
        .join(""),
    ).toBe("2 files+12-1");
    fireEvent.click(chip);
    expect(view.inspection.experimental_panelCalls).toEqual([
      {
        method: "openTab",
        options: {
          tab: expect.objectContaining({ id: "checkpoints" }),
          target: { turn: 1 },
        },
      },
    ]);
  });

  it("stays empty on other replies of the turn", async () => {
    const view = renderSlot(footer, props(15), {
      pluginId: "mx-checkpoints",
      experimental_rpcContract: checkpointsRpcContract,
      rpc: { list: listRpc },
    });
    await waitFor(() => expect(view.inspection.rpcCalls).toHaveLength(1));
    await act(async () => {});
    expect(view.container.textContent).toBe("");
  });
});

describe("message actions", () => {
  const byId = new Map(app.messageActions.map((entry) => [entry.id, entry]));
  const item = (id: string) => {
    const registration = byId.get(id);
    if (registration?.experimental_item === undefined) {
      throw new Error(`missing ${id}`);
    }
    return registration.experimental_item as (
      input: ExperimentalMessageActionItemInput<ActionData>,
    ) => { label: string; run(input: unknown): void } | null;
  };

  it("offers restore, roll back and fork on the last reply of a finished turn only", () => {
    for (const id of [
      "restore-files",
      "rollback-chat",
      "fork-workspace-at-turn",
    ]) {
      expect(item(id)(itemInput())).not.toBeNull();
      expect(item(id)(itemInput({ role: "user" }))).toBeNull();
      expect(
        item(id)(itemInput({ sourceSeqEnd: 41, experimental_messageSeq: 41 })),
      ).toBeNull();
      expect(item(id)(itemInput({ experimental_settled: false }))).toBeNull();
    }
  });

  it("offers roll back and fork only when the chat's agent can fork from that turn", () => {
    const finished = checkpoints.slice(0, 2);
    for (const id of ["rollback-chat", "fork-workspace-at-turn"]) {
      const none = { fork: false, rewind: false };
      expect(item(id)(itemInput({}, none))).toBeNull();
      const tip = { fork: true, rewind: false };
      expect(item(id)(itemInput({}, tip))).toBeNull();
      expect(item(id)(itemInput({}, tip, finished))).toBeNull();
      expect(
        item(id)(
          itemInput(
            { sourceSeqEnd: 38, experimental_messageSeq: 38 },
            tip,
            finished,
          ),
        ),
      ).not.toBeNull();
    }
    expect(
      item("restore-files")(itemInput({}, { fork: false, rewind: false })),
    ).not.toBeNull();
    expect(canForkTurn(checkpoints, 2, { fork: true, rewind: false })).toBe(
      false,
    );
    expect(canForkTurn(checkpoints, 1, FULL_FORK)).toBe(true);
  });

  it("asks for confirmation before restoring files", () => {
    item("restore-files")(itemInput())?.run({
      invokedFrom: "menu",
      confirm() {},
    });
    expect(currentConfirm()).toMatchObject({
      title: "Restore files to after turn 1?",
      success: "Files restored to how they were after turn 1.",
      operation: {
        method: "restore",
        input: { threadId: "thr_1", turn: 1, point: "end" },
      },
    });
  });

  it("opens the turn's changes in the Checkpoints tab", () => {
    const input = itemInput({ sourceSeqEnd: 38, experimental_messageSeq: 38 });
    const action = item("show-turn-changes")(input);
    expect(action?.label).toBe("Show turn 2 changes");
  });
});

describe("confirm overlay", () => {
  const overlay = app.appOverlays[0];
  if (overlay === undefined) throw new Error("missing overlay");

  it("forks to a new workspace after confirmation and opens the new chat", async () => {
    const view = renderSlot(
      overlay,
      {},
      {
        pluginId: "mx-checkpoints",
        experimental_rpcContract: checkpointsRpcContract,
        rpc: {
          forkToWorkspace: () => ({
            threadId: "thr_fork",
            environmentId: "env-2",
          }),
        },
      },
    );
    const fork = byIdFork();
    act(() => {
      void fork?.run({ invokedFrom: "menu", confirm() {} });
    });
    const dialog = await screen.findByRole("alertdialog");
    expect(dialog.textContent).toContain("Fork a new workspace at turn 1?");
    fireEvent.click(screen.getByRole("button", { name: "Fork workspace" }));
    await waitFor(() =>
      expect(view.inspection.navigateCalls).toEqual([
        { method: "toThread", threadId: "thr_fork" },
      ]),
    );
    expect(view.inspection.rpcCalls).toEqual([
      {
        method: "forkToWorkspace",
        input: { threadId: "thr_1", turn: 1, sourceSeqEnd: 19 },
      },
    ]);
    expect(currentConfirm()).toBeNull();
  });

  it("does nothing when cancelled", async () => {
    const view = renderSlot(
      overlay,
      {},
      {
        pluginId: "mx-checkpoints",
        experimental_rpcContract: checkpointsRpcContract,
        rpc: {},
      },
    );
    act(() => {
      clearConfirm();
      restoreItemRun();
    });
    await screen.findByRole("alertdialog");
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(view.inspection.rpcCalls).toEqual([]);
  });

  function byIdFork() {
    const registration = app.messageActions.find(
      (entry) => entry.id === "fork-workspace-at-turn",
    );
    return registration?.experimental_item?.(
      itemInput() as unknown as ExperimentalMessageActionItemInput<unknown>,
    );
  }

  function restoreItemRun() {
    const registration = app.messageActions.find(
      (entry) => entry.id === "restore-files",
    );
    void registration
      ?.experimental_item?.(
        itemInput() as unknown as ExperimentalMessageActionItemInput<unknown>,
      )
      ?.run({ invokedFrom: "menu", confirm() {} });
  }
});

describe("checkpoints tab", () => {
  const registered = app.tabs[0];
  if (registered === undefined) throw new Error("missing tab");
  const tab = registered as unknown as {
    component: ComponentType<ExperimentalThreadTabProps>;
  };
  const props: ExperimentalThreadTabProps = {
    threadId: "thr_1",
    environment: { id: "env-1" },
  };

  it("lists turns newest first and opens the targeted turn with its diff", async () => {
    const view = renderSlot(tab, props, {
      pluginId: "mx-checkpoints",
      experimental_rpcContract: checkpointsRpcContract,
      rpc: {
        list: listRpc,
        spotlightStatus: () => noSpotlight,
        turnDiff: () => ({
          truncated: false,
          files: [
            {
              path: "src/new.ts",
              status: "deleted",
              patch: "diff --git a/src/new.ts b/src/new.ts\n",
              binary: false,
              tooLarge: false,
            },
          ],
        }),
      },
      experimental_fixedTabTarget: {
        tabId: "checkpoints",
        target: { turn: 2 },
      },
      ...forkEnv(FULL_FORK),
    });
    const rows = await screen.findAllByRole("button", { expanded: false });
    expect(rows.map((row) => row.textContent?.slice(0, 6))).toEqual([
      "Turn 3",
      "Turn 1",
    ]);
    const open = screen.getByRole("button", { expanded: true });
    expect(open.textContent).toContain("Turn 2");
    const diff = await screen.findByTestId("bb-diff");
    expect(diff.getAttribute("data-path")).toBe("src/new.ts");
    expect(view.inspection.rpcCalls).toContainEqual({
      method: "turnDiff",
      input: { threadId: "thr_1", turn: 2 },
    });
    expect(screen.queryByText("Spotlight")).toBeNull();

    fireEvent.click(
      screen.getByRole("button", { name: "Restore to after turn 2" }),
    );
    expect(currentConfirm()?.operation).toEqual({
      method: "restore",
      input: { threadId: "thr_1", turn: 2, point: "end" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Roll back chat" }));
    expect(currentConfirm()?.operation).toEqual({
      method: "rollbackChat",
      input: { threadId: "thr_1", turn: 2, sourceSeqEnd: 38 },
    });
  });

  it("hides roll back and fork when the chat's agent cannot fork from the turn", async () => {
    renderSlot(tab, props, {
      pluginId: "mx-checkpoints",
      experimental_rpcContract: checkpointsRpcContract,
      rpc: {
        list: listRpc,
        spotlightStatus: () => noSpotlight,
        turnDiff: () => ({ truncated: false, files: [] }),
      },
      experimental_fixedTabTarget: {
        tabId: "checkpoints",
        target: { turn: 2 },
      },
      ...forkEnv({ fork: true, rewind: false }),
    });
    expect(
      await screen.findByRole("button", { name: "Restore to after turn 2" }),
    ).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Roll back chat" })).toBeNull();
    expect(
      screen.queryByRole("button", { name: "Fork to new workspace" }),
    ).toBeNull();
  });

  it("offers spotlight for a worktree and undo for the last restore", async () => {
    renderSlot(tab, props, {
      pluginId: "mx-checkpoints",
      experimental_rpcContract: checkpointsRpcContract,
      rpc: {
        list: () => ({
          checkpoints,
          restores: [
            {
              id: "r1",
              threadId: "thr_1",
              label: "Files before restoring to after turn 1",
              createdAt: 0,
            },
          ],
        }),
        spotlightStatus: () => ({
          available: true,
          reason: null,
          targetRoot: "/repo",
          session: null,
        }),
      },
    });
    fireEvent.click(
      await screen.findByRole("button", { name: "Start spotlight" }),
    );
    expect(currentConfirm()?.operation).toEqual({
      method: "spotlightStart",
      input: { environmentId: "env-1" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Undo restore" }));
    expect(currentConfirm()?.operation).toEqual({
      method: "undoRestore",
      input: { threadId: "thr_1", restoreId: "r1" },
    });
  });

  it("shows a running spotlight with a stop button", async () => {
    renderSlot(tab, props, {
      pluginId: "mx-checkpoints",
      experimental_rpcContract: checkpointsRpcContract,
      rpc: {
        list: listRpc,
        spotlightStatus: () => ({
          available: true,
          reason: null,
          targetRoot: "/repo",
          session: {
            workspaceRoot: "/ws",
            targetRoot: "/repo",
            baseCommit: "a".repeat(40),
            appliedCommit: "b".repeat(40),
            startedAt: 0,
            syncedAt: 0,
            error: null,
            active: true,
          },
        }),
      },
    });
    expect(
      await screen.findByText("Showing this workspace's changes in /repo."),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Stop spotlight" }));
    expect(currentConfirm()?.operation).toEqual({
      method: "spotlightStop",
      input: { environmentId: "env-1" },
    });
  });
});
