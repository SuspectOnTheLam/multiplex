import { readFileSync, statSync, writeFileSync } from "node:fs";
import path from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  createFakePluginHost,
  makeThreadResponse,
  type FakePluginHost,
} from "@get-bb/plugin-sdk/testing";
import plugin, { API_KEY_FILE } from "./server";
import {
  BAD_KEY,
  GOOD_KEY,
  createFakeLinear,
  type FakeLinear,
} from "./testing/fake-linear";

const issues = [
  {
    id: "iss-1",
    identifier: "ENG-1",
    title: "Fix login redirect",
    description: "Users land on a blank page after signing in.",
    stateType: "started",
    stateName: "In Progress",
  },
  { id: "iss-2", identifier: "ENG-2", title: "Write docs" },
];

let linear: FakeLinear;
const hosts: FakePluginHost[] = [];

function keyFile(host: FakePluginHost): string {
  return path.join(host.bb.storage.experimental_directory(), API_KEY_FILE);
}

async function load({
  apiKey,
  ...settings
}: Record<string, string> = {}): Promise<FakePluginHost> {
  const host = createFakePluginHost({ pluginId: "mx-linear", settings });
  hosts.push(host);
  if (apiKey !== undefined) writeFileSync(keyFile(host), apiKey);
  plugin(host.bb);
  return host;
}

function allLogText(host: FakePluginHost): string {
  return host.harness.inspection.logEntries
    .map((entry) => entry.message)
    .join("\n");
}

beforeEach(() => {
  linear = createFakeLinear(issues.map((issue) => ({ ...issue })));
  vi.stubGlobal("fetch", linear.fetch);
});

afterEach(async () => {
  for (const host of hosts.splice(0)) await host.harness.lifecycle.dispose();
  vi.unstubAllGlobals();
});

describe("registration", () => {
  it("keeps the key out of the generic settings form and registers its surfaces", async () => {
    const host = await load();
    const registrations = host.harness.inspection.registrations;
    expect(Object.keys(registrations.settingsDescriptors).sort()).toEqual([
      "defaultProject",
      "linkBack",
    ]);
    expect(registrations.rpcMethods).toEqual(
      expect.arrayContaining([
        "status",
        "connect",
        "test",
        "disconnect",
        "issues",
        "issue",
        "startWorkspace",
        "threadIssue",
        "linkThread",
        "unlinkThread",
        "linkBack",
        "links",
      ]),
    );
    expect(registrations.mentionProviders).toEqual([
      expect.objectContaining({ id: "issue", triggers: ["#", "@"] }),
    ]);
    expect(registrations.cli?.name).toBe("linear");
  });
});

describe("connection", () => {
  it("reports disconnected without a key and makes no request", async () => {
    const host = await load();
    await expect(
      host.harness.behavior.callRpc("status", null),
    ).resolves.toEqual({
      state: "disconnected",
      viewer: null,
      organization: null,
      error: null,
      linkBack: "attachment",
    });
    expect(linear.calls).toHaveLength(0);
  });

  it("refuses a key Linear rejects and keeps nothing", async () => {
    const host = await load();
    await expect(
      host.harness.behavior.callRpc("connect", { apiKey: BAD_KEY }),
    ).rejects.toThrow(/rejected the API key/u);
    await expect(
      host.harness.behavior.callRpc("status", null),
    ).resolves.toMatchObject({ state: "disconnected" });
    expect(() => statSync(keyFile(host))).toThrow();
    expect(allLogText(host)).not.toContain(BAD_KEY);
  });

  it("connects, tests and disconnects with a good key", async () => {
    const host = await load();
    const connected = await host.harness.behavior.callRpc("connect", {
      apiKey: ` ${GOOD_KEY} `,
    });
    expect(connected).toMatchObject({
      state: "connected",
      viewer: { name: "wil", email: "wil@example.com" },
      organization: { name: "Acme", urlKey: "acme" },
    });
    await expect(
      host.harness.behavior.callRpc("test", null),
    ).resolves.toMatchObject({
      state: "connected",
    });
    expect(linear.calls.every((call) => call.authorization === GOOD_KEY)).toBe(
      true,
    );
    expect(readFileSync(keyFile(host), "utf8")).toBe(GOOD_KEY);
    expect(statSync(keyFile(host)).mode & 0o777).toBe(
      process.platform === "win32" ? 0o666 : 0o600,
    );
    await expect(
      host.harness.behavior.callRpc("disconnect", null),
    ).resolves.toMatchObject({ state: "disconnected" });
    expect(() => statSync(keyFile(host))).toThrow();
    await expect(
      host.harness.behavior.callRpc("status", null),
    ).resolves.toMatchObject({
      state: "disconnected",
    });
    expect(allLogText(host)).not.toContain(GOOD_KEY);
  });

  it("rejects keys with spaces before calling Linear", async () => {
    const host = await load();
    await expect(
      host.harness.behavior.callRpc("connect", { apiKey: "lin api key" }),
    ).rejects.toThrow(/no spaces/u);
    expect(linear.calls).toHaveLength(0);
  });

  it("reports a stored key that stopped working", async () => {
    const host = await load({ apiKey: BAD_KEY });
    await expect(
      host.harness.behavior.callRpc("status", null),
    ).resolves.toMatchObject({
      state: "error",
      error: expect.stringMatching(/rejected the API key/u),
    });
  });
});

describe("issues", () => {
  it("lists and searches issues", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    const assigned = (await host.harness.behavior.callRpc("issues", {
      scope: "assigned",
    })) as { issues: { identifier: string }[] };
    expect(assigned.issues.map((issue) => issue.identifier)).toEqual([
      "ENG-1",
      "ENG-2",
    ]);
    const active = (await host.harness.behavior.callRpc("issues", {
      scope: "active",
    })) as { issues: { identifier: string }[] };
    expect(active.issues.map((issue) => issue.identifier)).toEqual(["ENG-1"]);
    const searched = (await host.harness.behavior.callRpc("issues", {
      scope: "all",
      query: "docs",
    })) as { issues: { identifier: string }[] };
    expect(searched.issues.map((issue) => issue.identifier)).toEqual(["ENG-2"]);
  });

  it("fails clearly without a key", async () => {
    const host = await load();
    await expect(
      host.harness.behavior.callRpc("issues", { scope: "assigned" }),
    ).rejects.toThrow(/not connected/u);
  });

  it("returns a prompt with the title, description and link", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    const result = (await host.harness.behavior.callRpc("issue", {
      id: "ENG-1",
    })) as { prompt: string; workspaceTitle: string; markdown: string };
    expect(result.workspaceTitle).toBe("ENG-1 Fix login redirect");
    expect(result.prompt).toContain("Fix login redirect");
    expect(result.prompt).toContain("Users land on a blank page");
    expect(result.prompt).toContain("https://linear.app/acme/issue/ENG-1");
    expect(result.markdown).toMatch(
      /^# Linear issue ENG-1: Fix login redirect/u,
    );
  });
});

describe("workspaces", () => {
  it("starts a titled workspace, links it, and seeds thread metadata", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    host.harness.sdk.stub("threads.spawn", () => ({ id: "thr_1" }));
    await expect(
      host.harness.behavior.callRpc("startWorkspace", {
        issueId: "ENG-1",
        projectId: "proj_1",
      }),
    ).resolves.toEqual({ threadId: "thr_1" });
    const [args] = host.harness.sdk.callsTo("threads.spawn")[0] as [
      Record<string, unknown>,
    ];
    expect(args).toMatchObject({
      projectId: "proj_1",
      environment: { type: "project-default" },
      title: "ENG-1 Fix login redirect",
      pluginMetadata: {
        linearIssue: {
          id: "iss-1",
          identifier: "ENG-1",
          url: "https://linear.app/acme/issue/ENG-1",
        },
      },
    });
    expect(String(args.prompt)).toContain("Users land on a blank page");
    const linked = (await host.harness.behavior.callRpc("threadIssue", {
      threadId: "thr_1",
    })) as { link: { issue: { identifier: string } } | null };
    expect(linked.link?.issue.identifier).toBe("ENG-1");
    await expect(host.harness.behavior.callRpc("links", null)).resolves.toEqual(
      {
        links: { "iss-1": ["thr_1"] },
      },
    );
  });

  it("uses an edited prompt and the default project", async () => {
    const host = await load({
      apiKey: GOOD_KEY,
      defaultProject: "proj_default",
    });
    host.harness.sdk.stub("threads.spawn", () => ({ id: "thr_2" }));
    const started = await host.harness.behavior.runCli([
      "start",
      "ENG-2",
      "--json",
    ]);
    expect(started).toMatchObject({ exitCode: 0 });
    expect(JSON.parse(started.stdout)).toEqual({ threadId: "thr_2" });
    await host.harness.behavior.callRpc("startWorkspace", {
      issueId: "ENG-2",
      projectId: "proj_x",
      prompt: "Just write the docs.",
    });
    const calls = host.harness.sdk.callsTo("threads.spawn") as [
      Record<string, unknown>,
    ][];
    expect(calls[0]?.[0]).toMatchObject({ projectId: "proj_default" });
    expect(calls[1]?.[0]).toMatchObject({
      projectId: "proj_x",
      prompt: "Just write the docs.",
      title: "ENG-2 Write docs",
    });
  });

  it("links and unlinks an existing thread", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    host.harness.sdk.stub("threads.updatePluginMetadata", () => ({}));
    await host.harness.behavior.callRpc("linkThread", {
      threadId: "thr_9",
      issueId: "ENG-2",
    });
    expect(host.harness.sdk.callsTo("threads.updatePluginMetadata")[0]).toEqual(
      [
        expect.objectContaining({
          threadId: "thr_9",
          set: {
            linearIssue: expect.objectContaining({ identifier: "ENG-2" }),
          },
        }),
      ],
    );
    await host.harness.behavior.callRpc("unlinkThread", { threadId: "thr_9" });
    await expect(
      host.harness.behavior.callRpc("threadIssue", { threadId: "thr_9" }),
    ).resolves.toEqual({ link: null });
  });
});

describe("link back", () => {
  async function linkedHost(linkBack: string): Promise<FakePluginHost> {
    const host = await load({ apiKey: GOOD_KEY, linkBack });
    host.harness.sdk.stub("threads.spawn", () => ({ id: "thr_1" }));
    host.harness.sdk.stub("threads.get", () => ({
      id: "thr_1",
      environmentId: "env_1",
    }));
    host.harness.sdk.stub("environments.get", () => ({
      id: "env_1",
      branchName: "bb/eng-1-fix-login-redirect-thr_1",
    }));
    host.harness.sdk.stub("plugins.callRpc", () => ({
      env_1: {
        outcome: "available",
        pullRequest: {
          url: "https://github.com/acme/app/pull/7",
          number: 7,
          title: "Fix login redirect",
        },
      },
    }));
    await host.harness.behavior.callRpc("startWorkspace", {
      issueId: "ENG-1",
      projectId: "proj_1",
    });
    return host;
  }

  it("attaches the pull request once when the thread goes idle", async () => {
    const host = await linkedHost("attachment");
    await host.harness.behavior.emitThreadEvent("thread.idle", {
      thread: makeThreadResponse({ id: "thr_1", environmentId: "env_1" }),
      lastAssistantText: null,
    });
    expect(linear.operations("MxLinearAttachUrl")).toHaveLength(1);
    expect(linear.operations("MxLinearAttachUrl")[0]?.variables).toEqual({
      issueId: "iss-1",
      url: "https://github.com/acme/app/pull/7",
      title: "Pull request #7: Fix login redirect",
    });
    expect(linear.operations("MxLinearComment")).toHaveLength(0);
    await expect(
      host.harness.behavior.callRpc("linkBack", { threadId: "thr_1" }),
    ).resolves.toEqual({ branch: "off", pullRequest: "already" });
    expect(linear.operations("MxLinearAttachUrl")).toHaveLength(1);
  });

  it("comments with the branch and pull request in comment mode", async () => {
    const host = await linkedHost("comment");
    await expect(
      host.harness.behavior.callRpc("linkBack", { threadId: "thr_1" }),
    ).resolves.toEqual({ branch: "posted", pullRequest: "posted" });
    const bodies = linear
      .operations("MxLinearComment")
      .map((call) => (call.variables.input as { body: string }).body);
    expect(bodies).toEqual([
      expect.stringContaining("`bb/eng-1-fix-login-redirect-thr_1`"),
      expect.stringContaining("https://github.com/acme/app/pull/7"),
    ]);
    await expect(
      host.harness.behavior.callRpc("linkBack", { threadId: "thr_1" }),
    ).resolves.toEqual({ branch: "already", pullRequest: "already" });
  });

  it("does nothing when turned off or without a pull request", async () => {
    const off = await linkedHost("off");
    await expect(
      off.harness.behavior.callRpc("linkBack", { threadId: "thr_1" }),
    ).resolves.toEqual({ branch: "off", pullRequest: "off" });
    const pending = await linkedHost("attachment");
    pending.harness.sdk.stub("plugins.callRpc", () => ({
      env_1: { outcome: "absent" },
    }));
    await expect(
      pending.harness.behavior.callRpc("linkBack", { threadId: "thr_1" }),
    ).resolves.toEqual({ branch: "off", pullRequest: "none" });
    expect(linear.operations("MxLinearAttachUrl")).toHaveLength(0);
  });

  it("ignores idle threads that are not linked", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    const { errors } = await host.harness.behavior.emitThreadEvent(
      "thread.idle",
      {
        thread: makeThreadResponse({ id: "thr_other" }),
        lastAssistantText: null,
      },
    );
    expect(errors).toEqual([]);
    expect(linear.calls).toHaveLength(0);
  });
});

describe("mentions", () => {
  it("suggests assigned issues on # and resolves issue markdown", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    const provider = host.harness.inspection.registrations.mentionProviders[0]!;
    const signal = new AbortController().signal;
    const items = await provider.search({
      trigger: "#",
      query: "",
      projectId: null,
      threadId: null,
      experimental_signal: signal,
    });
    expect(items).toEqual([
      {
        id: "ENG-1",
        title: "ENG-1 Fix login redirect",
        subtitle: "In Progress · Engineering",
      },
      {
        id: "ENG-2",
        title: "ENG-2 Write docs",
        subtitle: "Todo · Engineering",
      },
    ]);
    await expect(
      provider.search({
        trigger: "@",
        query: "",
        projectId: null,
        threadId: null,
        experimental_signal: signal,
      }),
    ).resolves.toEqual([]);
    const resolved = await provider.resolve("ENG-1");
    expect(resolved.context).toContain(
      "# Linear issue ENG-1: Fix login redirect",
    );
    expect(resolved.context).toContain("Users land on a blank page");
  });

  it("returns nothing when Linear is not connected", async () => {
    const host = await load();
    const provider = host.harness.inspection.registrations.mentionProviders[0]!;
    await expect(
      provider.search({
        trigger: "#",
        query: "login",
        projectId: null,
        threadId: null,
        experimental_signal: new AbortController().signal,
      }),
    ).resolves.toEqual([]);
  });
});

describe("cli", () => {
  it("prints status, issues and one issue", async () => {
    const host = await load({ apiKey: GOOD_KEY });
    await expect(
      host.harness.behavior.runCli(["status"]),
    ).resolves.toMatchObject({
      exitCode: 0,
      stdout: "Connected as wil (Acme).",
    });
    const listed = await host.harness.behavior.runCli([
      "issues",
      "--scope",
      "all",
    ]);
    expect(listed.stdout.split("\n")[0]).toMatch(
      /^ENG-1\tFix login redirect\t/u,
    );
    const one = await host.harness.behavior.runCli(["issue", "ENG-2"]);
    expect(one.stdout).toContain("# Linear issue ENG-2: Write docs");
  });

  it("explains a missing key", async () => {
    const host = await load();
    const result = await host.harness.behavior.runCli(["issues"]);
    expect(result.exitCode).not.toBe(0);
    expect(result.stderr).toMatch(/not connected/u);
  });
});
