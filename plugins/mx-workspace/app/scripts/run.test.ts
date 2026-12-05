import { beforeEach, describe, expect, it, vi } from "vitest";
import type { BbNavigate, PluginBrowserBbSdk } from "@get-bb/plugin-sdk/app";

const toastError = vi.hoisted(() => vi.fn());
vi.mock("sonner", () => ({ toast: { error: toastError } }));

const { runSetupScript, runWorkspaceScript, setupCommand } =
  await import("./run.js");

interface FakeSession {
  id: string;
  title: string;
  status: string;
}

function encode(text: string): string {
  return btoa(text);
}

function decode(base64: string): string {
  return atob(base64);
}

function fakeContext(options: {
  files: Record<string, string>;
  sessions?: FakeSession[];
}) {
  const reads: string[] = [];
  const closed: string[] = [];
  const created: { title: string }[] = [];
  const inputs: string[] = [];
  const opened: string[] = [];
  const sdk = {
    threads: {
      get: async () => ({ id: "t1", environmentId: "env-a" }),
    },
    environments: {
      get: async () => ({ id: "env-a", hostId: "host-1", path: "/w/env-a" }),
    },
    files: {
      read: async ({ path }: { path: string }) => {
        reads.push(path);
        const relative = path.slice("/w/env-a/".length);
        const content = options.files[relative];
        if (content === undefined) throw new Error("ENOENT");
        return { content: encode(content), contentEncoding: "base64" };
      },
    },
    terminals: {
      list: async () => ({ sessions: options.sessions ?? [] }),
      close: async ({ terminalId }: { terminalId: string }) => {
        closed.push(terminalId);
        return {};
      },
      create: async ({ title }: { title: string }) => {
        created.push({ title });
        return { id: `term-${created.length}` };
      },
      input: async ({ dataBase64 }: { dataBase64: string }) => {
        inputs.push(decode(dataBase64));
        return {};
      },
    },
  } as unknown as PluginBrowserBbSdk;
  const navigate = {
    experimental_openTerminal: async ({
      terminalId,
    }: {
      terminalId: string;
    }) => {
      opened.push(terminalId);
    },
  } as unknown as BbNavigate;
  return { sdk, navigate, reads, closed, created, inputs, opened };
}

beforeEach(() => {
  toastError.mockReset();
});

describe("runWorkspaceScript", () => {
  it("runs the script from .multiplex/settings.toml ahead of older settings files", async () => {
    const context = fakeContext({
      files: {
        ".multiplex/settings.toml": '[scripts]\nrun = "pnpm dev"',
        "conductor.json": '{"scripts":{"run":"npm start"}}',
      },
    });
    await runWorkspaceScript(context, "t1");
    expect(context.inputs).toEqual(["pnpm dev\n"]);
    expect(context.created).toEqual([{ title: "Run" }]);
    expect(context.opened).toEqual(["term-1"]);
    expect(context.reads).toContain("/w/env-a/.multiplex/settings.toml");
  });

  it("shows the run in the workspace inspector instead of a terminal tab when it can", async () => {
    const context = fakeContext({
      files: { ".multiplex/settings.toml": '[scripts]\nrun = "pnpm dev"' },
    });
    const openTab = vi.fn(() => true);
    await runWorkspaceScript({ ...context, panel: { openTab } }, "t1");
    expect(context.inputs).toEqual(["pnpm dev\n"]);
    expect(context.opened).toEqual([]);
    expect(openTab).toHaveBeenCalledWith({
      tab: {
        id: "workspace",
        context: { kind: "thread" },
        availability: "fixed",
      },
    });
  });

  it("falls back to the older settings formats", async () => {
    const context = fakeContext({
      files: { ".conductor/settings.toml": '[scripts]\nrun = "make dev"' },
    });
    await runWorkspaceScript(context, "t1");
    expect(context.inputs).toEqual(["make dev\n"]);
  });

  it("stops a running Run terminal first unless the run mode is concurrent", async () => {
    const sessions = [
      { id: "old-run", title: "Run", status: "running" },
      { id: "shell", title: "Shell", status: "running" },
      { id: "done", title: "Run", status: "exited" },
    ];
    const nonconcurrent = fakeContext({
      files: { ".multiplex/settings.toml": '[scripts]\nrun = "x"' },
      sessions,
    });
    await runWorkspaceScript(nonconcurrent, "t1");
    expect([...new Set(nonconcurrent.closed)]).toEqual(["old-run"]);

    const concurrent = fakeContext({
      files: {
        ".multiplex/settings.toml":
          '[scripts]\nrun = "x"\nrunMode = "concurrent"',
      },
      sessions,
    });
    await runWorkspaceScript(concurrent, "t1");
    expect(concurrent.closed).toEqual([]);
  });

  it("explains where to put a run script when there is none", async () => {
    const context = fakeContext({ files: {} });
    await runWorkspaceScript(context, "t1");
    expect(context.created).toEqual([]);
    expect(toastError).toHaveBeenCalledWith(
      expect.stringContaining(".multiplex/settings.toml"),
    );
  });
});

describe("runSetupScript", () => {
  it("prefers [scripts] setup, else runs bb's setup script", async () => {
    const configured = fakeContext({
      files: {
        ".multiplex/settings.toml": '[scripts]\nsetup = "pnpm install"',
        ".bb-env-setup.sh": "echo hi",
      },
    });
    await runSetupScript(configured, "t1");
    expect(configured.inputs).toEqual(["pnpm install\n"]);
    expect(configured.created).toEqual([{ title: "Setup" }]);

    const bbScript = fakeContext({ files: { ".bb-env-setup.sh": "echo hi" } });
    await runSetupScript(bbScript, "t1");
    expect(bbScript.inputs).toEqual(["env bash .bb-env-setup.sh\n"]);
  });

  it("says so when the workspace has no setup script", async () => {
    const context = fakeContext({ files: {} });
    await runSetupScript(context, "t1");
    expect(context.created).toEqual([]);
    expect(toastError).toHaveBeenCalledWith(
      expect.stringContaining("No setup script"),
    );
  });
});

describe("setupCommand", () => {
  it("returns null with neither script", () => {
    expect(setupCommand({ setup: null }, false)).toBeNull();
    expect(setupCommand({ setup: null }, true)).toBe(
      "env bash .bb-env-setup.sh",
    );
    expect(setupCommand({ setup: "make" }, true)).toBe("make");
  });
});
