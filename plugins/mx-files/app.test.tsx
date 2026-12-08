// @vitest-environment jsdom
import { cleanup, fireEvent, screen, waitFor } from "@testing-library/react";
import type { ComponentType } from "react";
import { afterEach, describe, expect, it } from "vitest";
import {
  loadPluginApp,
  renderSlot,
  type PluginSdkTestFakes,
} from "@get-bb/plugin-sdk/testing/app";
import type {
  ExperimentalEnvironmentState,
  ExperimentalThreadTabProps,
} from "@get-bb/plugin-sdk/app";
import { resetFormsForTest } from "./app/search/model.js";
import { resetExpandedForTest } from "./app/tree/model.js";
import {
  filesRpcContract,
  type FileListing,
  type SearchResult,
} from "./contract.js";

const app = await loadPluginApp(() => import("./app"));

afterEach(() => {
  cleanup();
  resetFormsForTest();
  resetExpandedForTest();
});

function visibleText(element: Element): string {
  let text = "";
  for (const node of element.childNodes) {
    if (node.nodeType === node.TEXT_NODE) text += node.textContent ?? "";
    if (!(node instanceof Element)) continue;
    if (node.getAttribute("aria-hidden") === "true") continue;
    if (node.classList.contains("sr-only")) continue;
    text += visibleText(node);
  }
  return text;
}

function expectNamesHoldVisibleText(container: Element): void {
  const buttons = [...container.querySelectorAll("button")];
  expect(buttons.length).toBeGreaterThan(0);
  for (const button of buttons) {
    const label = button.getAttribute("aria-label");
    if (label === null) continue;
    const visible = visibleText(button).replace(/\s+/gu, " ").trim();
    expect(label.toLowerCase()).toContain(visible.toLowerCase());
  }
}

function environmentState(phase = "active"): ExperimentalEnvironmentState {
  return {
    status: "ready",
    environment: {
      id: "env-a",
      name: null,
      projectId: "p1",
      hostId: "host-1",
      path: "/w/env-a",
      additionalPaths: [],
      isGitRepo: true,
      isWorktree: true,
      branchName: "feature",
      baseBranch: "main",
      defaultBranch: "main",
      mergeBaseBranch: "main",
      status: "ready",
      statusMessage: null,
      environmentProviderId: "git-worktree",
      lifecycle: { phase, retireAt: null, teardown: null },
      hostLifecycle: "active",
      environmentProviderSelection: null,
      environmentProviderInstanceKey: null,
      managed: true,
      heldBy: null,
      workspaceProvisionType: "managed-worktree",
      createdAt: 0,
      updatedAt: 0,
      label: "Working locally",
      host: null,
    },
  } as unknown as ExperimentalEnvironmentState;
}

function tab(id: string): {
  component: ComponentType<ExperimentalThreadTabProps>;
  useVisible: (props: ExperimentalThreadTabProps) => boolean;
} {
  const registered = app.tabs.find((entry) => entry.id === id);
  if (registered === undefined || registered.context.kind !== "thread")
    throw new Error(`missing tab ${id}`);
  return registered as never;
}

const props: ExperimentalThreadTabProps = {
  threadId: "t1",
  environment: { id: "env-a" },
};

const searchResult: SearchResult = {
  engine: "git-grep",
  files: [
    {
      path: "src/app.ts",
      matches: [
        { line: 12, column: 7, preview: "const hello = 1;", ranges: [[6, 11]] },
      ],
      total: 1,
    },
    {
      path: "README.md",
      matches: [
        { line: 1, column: 1, preview: "hello world", ranges: [[0, 5]] },
        { line: 4, column: 3, preview: "  hello", ranges: [[2, 7]] },
      ],
      total: 3,
    },
  ],
  matchCount: 3,
  truncated: true,
  error: null,
  durationMs: 4,
};

const listing: FileListing = {
  git: true,
  files: ["src/app.ts", "src/util.ts", "README.md", "notes.txt"],
  changes: { "src/app.ts": "modified", "notes.txt": "untracked" },
  ignored: [],
  truncated: false,
};

describe("registrations", () => {
  it("adds Search, All files and Artifacts tabs and a Mod+Shift+F command", () => {
    expect(app.tabs.map((entry) => [entry.id, entry.title])).toEqual([
      ["search", "Search"],
      ["files", "All files"],
      ["artifacts", "Artifacts"],
    ]);
    const command = app.commands.find(
      (entry) => entry.id === "search-in-files",
    );
    expect(command?.defaultShortcut).toMatchObject({
      key: "f",
      mod: true,
      shift: true,
      alt: false,
    });
  });

  function Visibility({
    id,
    ...tabProps
  }: ExperimentalThreadTabProps & { id: string }) {
    return (
      <span data-testid="visible">{String(tab(id).useVisible(tabProps))}</span>
    );
  }

  it("hides the Artifacts and All files tabs when their settings are off", () => {
    renderSlot(
      { component: Visibility },
      { ...props, id: "artifacts" },
      {
        settings: { showArtifactsTab: false },
      },
    );
    expect(screen.getByTestId("visible").textContent).toBe("false");
    cleanup();
    renderSlot(
      { component: Visibility },
      { ...props, id: "files" },
      { settings: { showFilesTab: false } },
    );
    expect(screen.getByTestId("visible").textContent).toBe("false");
    cleanup();
    renderSlot(
      { component: Visibility },
      { ...props, id: "artifacts" },
      { settings: {} },
    );
    expect(screen.getByTestId("visible").textContent).toBe("true");
    cleanup();
    renderSlot(
      { component: Visibility },
      { threadId: "t1", environment: null, id: "search" },
      {},
    );
    expect(screen.getByTestId("visible").textContent).toBe("false");
  });
});

describe("Search tab", () => {
  it("says a chat without a workspace has nothing to search", () => {
    renderSlot(tab("search"), { threadId: "t1", environment: null });
    expect(screen.getByText(/no workspace to search/)).toBeTruthy();
  });

  it("searches as you type, groups results by file and opens a result at its line", async () => {
    const view = renderSlot(tab("search"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        search: () => searchResult,
        watch: () => ({ watching: true, message: null }),
      },
    });
    fireEvent.change(
      screen.getByRole("searchbox", { name: "Search in files" }),
      {
        target: { value: "hello" },
      },
    );
    fireEvent.click(screen.getByRole("button", { name: "Match case" }));
    await waitFor(() => {
      expect(
        view.container.querySelector("[data-mx-files-search-summary]")
          ?.textContent,
      ).toBe("3 results in 2 files, more not shown");
    });
    expect(
      view.rpcCalls.filter((call) => call.method === "search").at(-1),
    ).toEqual({
      method: "search",
      input: {
        environmentId: "env-a",
        query: "hello",
        caseSensitive: true,
        wholeWord: false,
        regex: false,
        include: [],
        exclude: [],
        includeIgnored: false,
      },
    });
    expect(
      [...view.container.querySelectorAll("mark")].map(
        (mark) => mark.textContent,
      ),
    ).toEqual(["hello", "hello", "hello"]);
    expect(screen.getByText("1+ more in this file")).toBeTruthy();
    expectNamesHoldVisibleText(view.container);
    expect(
      screen
        .getByRole("button", { name: "Match whole word" })
        .getAttribute("aria-label"),
    ).toBeNull();
    fireEvent.click(
      screen.getByRole("button", {
        name: "src/app.ts line 12: const hello = 1;",
      }),
    );
    expect(view.navigateCalls).toContainEqual({
      method: "experimental_openFilePreview",
      options: {
        target: {
          kind: "workspace",
          environmentId: "env-a",
          path: "src/app.ts",
        },
        location: { kind: "line", line: 12, column: 7 },
      },
    });
  });

  it("passes include and exclude patterns and shows engine errors", async () => {
    const view = renderSlot(tab("search"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        search: () => ({
          ...searchResult,
          files: [],
          matchCount: 0,
          truncated: false,
          error: "regex parse error",
        }),
        watch: () => ({ watching: true, message: null }),
      },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "Files to include and exclude" }),
    );
    fireEvent.change(
      screen.getByRole("textbox", { name: "Files to include" }),
      {
        target: { value: "src/**, *.ts" },
      },
    );
    fireEvent.change(
      screen.getByRole("textbox", { name: "Files to exclude" }),
      {
        target: { value: "dist" },
      },
    );
    fireEvent.click(
      screen.getByRole("button", { name: "Use regular expression" }),
    );
    fireEvent.change(
      screen.getByRole("searchbox", { name: "Search in files" }),
      {
        target: { value: "(" },
      },
    );
    await waitFor(() =>
      expect(screen.getByText("regex parse error")).toBeTruthy(),
    );
    expect(
      view.rpcCalls.filter((call) => call.method === "search").at(-1)?.input,
    ).toMatchObject({
      regex: true,
      include: ["src/**", "*.ts"],
      exclude: ["dist"],
    });
  });

  it("fills the query from the command's target", async () => {
    renderSlot(tab("search"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        search: () => searchResult,
        watch: () => ({ watching: true, message: null }),
      },
      experimental_fixedTabTarget: {
        tabId: "search",
        target: { query: "needle" },
      },
    });
    await waitFor(() => {
      expect(
        (
          screen.getByRole("searchbox", {
            name: "Search in files",
          }) as HTMLInputElement
        ).value,
      ).toBe("needle");
    });
  });

  it("explains that an archived workspace has no files", () => {
    renderSlot(tab("search"), props, {
      environments: { "env-a": environmentState("destroyed") },
    });
    expect(screen.getByText(/archived/)).toBeTruthy();
  });
});

describe("All files tab", () => {
  it("draws the tree with change marks, expands folders and opens files", async () => {
    const view = renderSlot(tab("files"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        listFiles: () => listing,
        watch: () => ({ watching: true, message: null }),
      },
    });
    await waitFor(() => {
      expect(
        view.container.querySelector("[data-mx-files-count]")?.textContent,
      ).toBe("4 files · 2 changed");
    });
    expect(
      [...view.container.querySelectorAll("[data-mx-files-path]")].map((node) =>
        node.getAttribute("data-mx-files-path"),
      ),
    ).toEqual(["src", "notes.txt", "README.md"]);
    expect(
      screen.getByRole("button", { name: "notes.txt, Untracked" }),
    ).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "src" }));
    expectNamesHoldVisibleText(view.container);
    fireEvent.click(screen.getByRole("button", { name: "app.ts, Modified" }));
    expect(view.navigateCalls).toContainEqual({
      method: "experimental_openFilePreview",
      options: {
        target: {
          kind: "workspace",
          environmentId: "env-a",
          path: "src/app.ts",
        },
        location: null,
      },
    });
  });

  it("filters by path", async () => {
    const view = renderSlot(tab("files"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        listFiles: () => listing,
        watch: () => ({ watching: true, message: null }),
      },
    });
    await waitFor(() =>
      expect(
        view.container.querySelector("[data-mx-files-count]"),
      ).toBeTruthy(),
    );
    fireEvent.change(screen.getByRole("searchbox", { name: "Filter files" }), {
      target: { value: "util" },
    });
    expect(
      [...view.container.querySelectorAll("[data-mx-files-path]")].map((node) =>
        node.getAttribute("data-mx-files-path"),
      ),
    ).toEqual(["src/util.ts"]);
  });

  it("shows ignored folders on request and loads them when opened", async () => {
    const view = renderSlot(tab("files"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        listFiles: (input: unknown) =>
          (input as { includeIgnored: boolean }).includeIgnored
            ? { ...listing, ignored: ["dist/"] }
            : listing,
        listDirectory: () => ({
          entries: [{ name: "bundle.js", directory: false }],
          truncated: false,
        }),
        watch: () => ({ watching: true, message: null }),
      },
    });
    await waitFor(() =>
      expect(
        view.container.querySelector("[data-mx-files-count]"),
      ).toBeTruthy(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Show ignored files" }));
    const dist = await screen.findByRole("button", { name: "dist, ignored" });
    fireEvent.click(dist);
    await screen.findByRole("button", { name: "bundle.js, ignored" });
    expect(view.rpcCalls).toContainEqual({
      method: "listDirectory",
      input: { environmentId: "env-a", path: "dist" },
    });
  });

  it("reloads when the host reports a change in the workspace", async () => {
    let calls = 0;
    const view = renderSlot(tab("files"), props, {
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        listFiles: () => {
          calls += 1;
          return calls === 1
            ? listing
            : { ...listing, files: [...listing.files, "added.ts"] };
        },
        watch: () => ({ watching: true, message: null }),
      },
    });
    await waitFor(() =>
      expect(
        view.container.querySelector("[data-mx-files-count]")?.textContent,
      ).toMatch(/^4 files/),
    );
    await waitFor(() =>
      expect(view.rpcCalls.some((call) => call.method === "watch")).toBe(true),
    );
    await view.emitRealtime("files-changed", {
      hostId: "other",
      root: "/w/env-a",
    });
    await view.emitRealtime("files-changed", {
      hostId: "host-1",
      root: "/w/env-a",
    });
    await waitFor(() =>
      expect(
        view.container.querySelector("[data-mx-files-count]")?.textContent,
      ).toMatch(/^5 files/),
    );
    expect(calls).toBe(2);
  });
});

describe("Artifacts tab", () => {
  it("lists chat storage files and workspace artifacts and opens them", async () => {
    const view = renderSlot(tab("artifacts"), props, {
      environments: { "env-a": environmentState() },
      threadStorageFiles: {
        t1: { status: "ready", files: [{ path: "plan.md", name: "plan.md" }] },
      },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        listDirectory: () => ({
          entries: [
            { name: "chart.png", directory: false },
            { name: "nested", directory: true },
          ],
          truncated: false,
        }),
        watch: () => ({ watching: true, message: null }),
      },
    });
    const card = await screen.findByRole("button", {
      name: "chart.png, Image, Workspace",
    });
    expect(screen.queryByText("nested")).toBeNull();
    expectNamesHoldVisibleText(view.container);
    fireEvent.click(card);
    fireEvent.click(
      screen.getByRole("button", { name: "plan.md, Document, Chat storage" }),
    );
    expect(view.navigateCalls).toEqual(
      expect.arrayContaining([
        {
          method: "experimental_openFilePreview",
          options: {
            target: {
              kind: "workspace",
              environmentId: "env-a",
              path: ".multiplex/artifacts/chart.png",
            },
            location: null,
          },
        },
        {
          method: "experimental_openFilePreview",
          options: {
            target: { kind: "thread-storage", threadId: "t1", path: "plan.md" },
            location: null,
          },
        },
      ]),
    );
  });

  it("imports picked files into .multiplex/artifacts", async () => {
    const writes: unknown[] = [];
    const sdk = {
      files: {
        write: async (input: unknown) => {
          writes.push(input);
          return { sha256: "x" };
        },
      },
    } as unknown as PluginSdkTestFakes;
    const view = renderSlot(tab("artifacts"), props, {
      sdk,
      environments: { "env-a": environmentState() },
      experimental_rpcContract: filesRpcContract,
      rpc: {
        listDirectory: () => ({
          entries: [{ name: "a.txt", directory: false }],
          truncated: false,
        }),
        watch: () => ({ watching: true, message: null }),
      },
    });
    await screen.findByRole("button", { name: "a.txt, Document, Workspace" });
    const picker = view.container.querySelector('input[type="file"]');
    if (picker === null) throw new Error("missing picker");
    fireEvent.change(picker, {
      target: { files: [new File(["hi"], "a.txt")] },
    });
    await waitFor(() => expect(writes).toHaveLength(1));
    expect(writes[0]).toEqual({
      hostId: "host-1",
      rootPath: "/w/env-a",
      path: "/w/env-a/.multiplex/artifacts/a (2).txt",
      content: "aGk=",
      contentEncoding: "base64",
      createParents: true,
    });
  });

  it("says an archived workspace's folder is gone but keeps chat files", () => {
    renderSlot(tab("artifacts"), props, {
      environments: { "env-a": environmentState("destroyed") },
      threadStorageFiles: {
        t1: { status: "ready", files: [{ path: "out.csv", name: "out.csv" }] },
      },
    });
    expect(screen.getByText(/archived/)).toBeTruthy();
    expect(
      screen.getByRole("button", { name: "out.csv, Data, Chat storage" }),
    ).toBeTruthy();
  });
});
