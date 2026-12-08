// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { loadPluginApp, renderSlot } from "@get-bb/plugin-sdk/testing/app";
import type {
  ExperimentalThreadInfoProps,
  PluginComposerApi,
  PluginNavPanelProps,
  PluginSidebarProject,
} from "@get-bb/plugin-sdk/app";
import type {
  ConnectionStatus,
  IssueDetail,
  IssueSummary,
  ThreadLink,
} from "./contract";
import { linearRpcContract } from "./contract";
import { selectedIdentifier } from "./app/IssuesPage";
import { branchSlug } from "./app/StartWorkspaceForm";

const app = await loadPluginApp(() => import("./app"));

afterEach(cleanup);

const connected: ConnectionStatus = {
  state: "connected",
  viewer: { name: "wil", email: "wil@example.com" },
  organization: { name: "Acme", urlKey: "acme" },
  error: null,
  linkBack: "attachment",
};

const disconnected: ConnectionStatus = {
  state: "disconnected",
  viewer: null,
  organization: null,
  error: null,
  linkBack: "attachment",
};

function summary(identifier: string, title: string): IssueSummary {
  return {
    id: `id-${identifier}`,
    identifier,
    title,
    url: `https://linear.app/acme/issue/${identifier}`,
    branchName: null,
    priority: 0,
    priorityLabel: null,
    updatedAt: "2026-12-01T00:00:00Z",
    state: { name: "Todo", type: "unstarted", color: null },
    team: { key: "ENG", name: "Engineering" },
    assignee: "wil",
    labels: [],
    project: null,
  };
}

const detail: IssueDetail = {
  ...summary("ENG-1", "Fix login redirect"),
  description: "Users land on a blank page.",
  comments: [],
};

const projects: PluginSidebarProject[] = [
  {
    id: "p1",
    name: "multiplex",
    isPersonal: false,
    href: "/projects/p1",
    settingsHref: "/projects/p1/settings",
  },
];

function issueRpc() {
  return {
    status: () => connected,
    issues: () => ({
      issues: [
        summary("ENG-1", "Fix login redirect"),
        summary("ENG-2", "Docs"),
      ],
    }),
    issue: () => ({
      issue: detail,
      markdown: "# Linear issue ENG-1",
      prompt: "Work on Linear issue ENG-1: Fix login redirect",
      workspaceTitle: "ENG-1 Fix login redirect",
    }),
    links: () => ({ links: {} }),
    startWorkspace: vi.fn(() => ({ threadId: "thr_new" })),
  };
}

describe("registrations", () => {
  it("adds the issues page, settings, thread surfaces and composer entry points", () => {
    expect(app.navPanels.map((panel) => panel.path)).toEqual(["issues"]);
    expect(app.settingsSections.map((section) => section.id)).toEqual([
      "account",
    ]);
    expect(app.threadContextItems.map((item) => item.id)).toEqual([
      "linear-issue",
    ]);
    expect(app.threadInfoRows.map((row) => row.id)).toEqual(["linear-issue"]);
    expect(app.composerCommands).toEqual([
      expect.objectContaining({
        id: "link-issue",
        defaultShortcut: expect.objectContaining({ key: "i", mod: true }),
      }),
    ]);
  });

  it("opens the issue picker from the plus menu and the command", async () => {
    const customization = app.composerCustomizations[0]!;
    const openPopup = vi.fn(() => true);
    const composer = {
      experimental_openPopup: openPopup,
    } as unknown as PluginComposerApi;
    await customization.plusMenu?.[0]?.run({
      composer,
    } as Parameters<
      NonNullable<typeof customization.plusMenu>[number]["run"]
    >[0]);
    await app.composerCommands[0]?.run({
      composer,
    } as Parameters<(typeof app.composerCommands)[number]["run"]>[0]);
    expect(openPopup.mock.calls).toEqual([["link-issue"], ["link-issue"]]);
  });
});

describe("settings section", () => {
  const section = () => app.settingsSections[0]!;

  it("connects with a pasted key", async () => {
    let status = disconnected;
    const connect = vi.fn((input: unknown) => {
      const { apiKey } = input as { apiKey: string };
      status = apiKey === "lin_api_ok" ? connected : disconnected;
      return status;
    });
    const view = renderSlot(
      section(),
      {},
      {
        pluginId: "mx-linear",
        experimental_rpcContract: linearRpcContract,
        rpc: { status: () => status, connect },
      },
    );
    const input = await screen.findByLabelText("Linear API key");
    expect(input.getAttribute("type")).toBe("password");
    expect(screen.getAllByLabelText("Linear API key")).toHaveLength(1);
    for (const list of view.container.querySelectorAll('[role="list"]')) {
      for (const child of list.children) {
        expect(child.getAttribute("role")).toBe("listitem");
      }
    }
    fireEvent.change(input, { target: { value: " lin_api_ok " } });
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    await screen.findByText("Connected as wil.");
    expect(connect).toHaveBeenCalledWith({ apiKey: "lin_api_ok" });
    expect(view.inspection.rpcCalls.map((call) => call.method)).toContain(
      "connect",
    );
  });

  it("shows a refused key", async () => {
    renderSlot(
      section(),
      {},
      {
        pluginId: "mx-linear",
        rpc: {
          status: () => disconnected,
          connect: () => {
            throw new Error("Linear rejected the API key.");
          },
        },
      },
    );
    fireEvent.change(await screen.findByLabelText("Linear API key"), {
      target: { value: "nope" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Connect" }));
    expect((await screen.findByRole("alert")).textContent).toContain(
      "rejected the API key",
    );
  });

  it("tests and removes a stored key", async () => {
    const disconnect = vi.fn(() => disconnected);
    const test = vi.fn(() => connected);
    renderSlot(
      section(),
      {},
      {
        pluginId: "mx-linear",
        rpc: { status: () => connected, test, disconnect },
      },
    );
    await screen.findByText("Connected as wil");
    fireEvent.click(screen.getByRole("button", { name: "Test connection" }));
    await screen.findByText("Linear accepted the key.");
    fireEvent.click(screen.getByRole("button", { name: "Remove key" }));
    await screen.findByText("The API key was removed.");
    expect(test).toHaveBeenCalledTimes(1);
    expect(disconnect).toHaveBeenCalledTimes(1);
  });
});

describe("issues page", () => {
  const page = () => app.navPanels[0]!;

  it("asks to connect when no key is stored", async () => {
    const view = renderSlot<PluginNavPanelProps>(
      page(),
      { subPath: "" },
      { pluginId: "mx-linear", rpc: { status: () => disconnected } },
    );
    fireEvent.click(
      await screen.findByRole("button", { name: "Connect Linear" }),
    );
    expect(view.inspection.navigateCalls).toEqual([
      expect.objectContaining({ method: "experimental_toSettings" }),
    ]);
  });

  it("lists issues and opens one by identifier", async () => {
    const view = renderSlot<PluginNavPanelProps>(
      page(),
      { subPath: "" },
      { pluginId: "mx-linear", rpc: issueRpc() },
    );
    await screen.findByText("Fix login redirect");
    fireEvent.click(screen.getByText("Docs"));
    expect(view.inspection.navigateCalls).toEqual([
      {
        method: "toPluginPanel",
        path: "issues",
        options: { subPath: "ENG-2" },
      },
    ]);
  });

  it("starts a workspace with the prefilled prompt", async () => {
    const rpc = issueRpc();
    const view = renderSlot<PluginNavPanelProps>(
      page(),
      { subPath: "ENG-1" },
      {
        pluginId: "mx-linear",
        rpc,
        sidebarThreads: { projects, status: "ready" },
      },
    );
    await screen.findByText("Users land on a blank page.");
    fireEvent.click(screen.getByRole("button", { name: "Start workspace" }));
    const prompt = (await screen.findByDisplayValue(
      "Work on Linear issue ENG-1: Fix login redirect",
    )) as HTMLTextAreaElement;
    expect(prompt.tagName).toBe("TEXTAREA");
    expect(screen.getByText("eng-1-fix-login-redirect")).toBeTruthy();
    const form = screen.getByRole("form", {
      name: "Start a workspace for ENG-1",
    });
    fireEvent.submit(form);
    await waitFor(() =>
      expect(rpc.startWorkspace).toHaveBeenCalledWith({
        issueId: "ENG-1",
        projectId: "p1",
        prompt: "Work on Linear issue ENG-1: Fix login redirect",
      }),
    );
    await waitFor(() =>
      expect(view.inspection.navigateCalls).toContainEqual({
        method: "toThread",
        threadId: "thr_new",
      }),
    );
  });

  it("drafts a new chat with the issue mentioned", async () => {
    const view = renderSlot<PluginNavPanelProps>(
      page(),
      { subPath: "ENG-1" },
      { pluginId: "mx-linear", rpc: issueRpc() },
    );
    fireEvent.click(
      await screen.findByRole("button", { name: "Draft in new chat" }),
    );
    expect(view.inspection.navigateCalls[0]).toMatchObject({
      method: "toCompose",
    });
    expect(JSON.stringify(view.inspection.navigateCalls[0])).toContain(
      '"provider":"issue","id":"ENG-1"',
    );
  });
});

describe("issue picker popup", () => {
  it("mentions the picked issue and links it to the thread", async () => {
    const popup = app.composerCustomizations[0]!.experimental_popups![0]!;
    const linkThread = vi.fn((input: unknown) => ({
      link: {
        threadId: (input as { threadId: string }).threadId,
        issue: {
          id: "id-ENG-1",
          identifier: "ENG-1",
          title: "Fix login redirect",
          url: "https://linear.app/acme/issue/ENG-1",
        },
        linkedAt: "2026-12-01T00:00:00Z",
        branchPosted: null,
        pullRequestPosted: null,
      } satisfies ThreadLink,
    }));
    const view = renderSlot(
      popup,
      {},
      {
        pluginId: "mx-linear",
        context: { threadId: "thr_1", projectId: "p1" },
        rpc: { ...issueRpc(), linkThread },
      },
    );
    const option = await screen.findByRole("option", {
      name: /ENG-1 Fix login redirect/u,
    });
    fireEvent.click(option);
    await waitFor(() =>
      expect(linkThread).toHaveBeenCalledWith({
        threadId: "thr_1",
        issueId: "ENG-1",
      }),
    );
    expect(view.inspection.composer.draft.mentions).toEqual([
      expect.objectContaining({
        kind: "plugin",
        provider: "issue",
        id: "ENG-1",
        label: "ENG-1",
      }),
    ]);
  });
});

describe("thread info row", () => {
  it("shows the linked issue", async () => {
    const row = app.threadInfoRows[0]!;
    renderSlot<ExperimentalThreadInfoProps>(
      row,
      { threadId: "thr_1", projectId: "p1", environment: null },
      {
        pluginId: "mx-linear",
        rpc: {
          threadIssue: () => ({
            link: {
              threadId: "thr_1",
              issue: {
                id: "id-ENG-1",
                identifier: "ENG-1",
                title: "Fix login redirect",
                url: "https://linear.app/acme/issue/ENG-1",
              },
              linkedAt: "2026-12-01T00:00:00Z",
              branchPosted: null,
              pullRequestPosted: null,
            },
          }),
        },
      },
    );
    expect(await screen.findByText("ENG-1")).toBeTruthy();
    expect(screen.getByText("Fix login redirect")).toBeTruthy();
  });
});

describe("helpers", () => {
  it("decodes the selected identifier and mirrors the branch slug", () => {
    expect(selectedIdentifier("")).toBeNull();
    expect(selectedIdentifier("ENG-1")).toBe("ENG-1");
    expect(selectedIdentifier("ENG%2D1/extra")).toBe("ENG-1");
    expect(branchSlug("ENG-1 Fix: login redirect!")).toBe(
      "eng-1-fix-login-redirect",
    );
  });
});
