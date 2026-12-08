import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Hono } from "hono";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { getPluginSettingsValues, type DbConnection } from "@bb/db";
import { createMigratedConnection } from "@bb/db/testing";
import type { Logger } from "@bb/logger";
import { registerPluginRoutes } from "../../../src/routes/plugins.js";
import { createPluginInstallJobs } from "../../../src/services/plugins/plugin-install-jobs.js";
import { createPluginUpdateJobs } from "../../../src/services/plugins/plugin-update-jobs.js";
import { createAiServiceRegistry } from "../../../src/services/ai/ai-service-registry.js";
import {
  createPluginService,
  type PluginService,
} from "../../../src/services/plugins/plugin-service.js";
import { testLogger } from "../../helpers/test-app.js";
import { createNoopTelemetryService } from "../../../src/services/system/telemetry.js";

const logger = testLogger as unknown as Logger;

interface ProjectSettingsHandle {
  get(): Promise<Record<string, unknown>>;
  experimental_getForProject(
    projectId: string,
  ): Promise<Record<string, unknown>>;
  experimental_setForProject(
    projectId: string,
    values: Record<string, unknown>,
  ): Promise<Record<string, unknown>>;
}

function handle(): ProjectSettingsHandle {
  return (globalThis as Record<string, unknown>)
    .__projectSettings as ProjectSettingsHandle;
}

describe("project-scoped plugin settings", () => {
  let db: DbConnection;
  let workDir: string;
  let service: PluginService;
  let app: Hono;

  beforeEach(async () => {
    db = createMigratedConnection();
    workDir = await mkdtemp(join(tmpdir(), "bb-plugin-project-settings-"));
    service = createPluginService({
      aiServices: createAiServiceRegistry(),
      telemetry: createNoopTelemetryService(),
      db,
      hub: {
        getDaemonSessionIdForHost: () => null,
        notifyPluginChanged: () => {},
        onWatchedTargets: () => () => {},
        notifyPluginSignal: () => 0,
        notifySystem: () => {},
      },
      logger,
      dataDir: join(workDir, "data"),
      appVersion: "0.9.0",
      loadTimeoutMs: 2000,
    });
    const rootDir = join(workDir, "bb-plugin-review");
    await mkdir(rootDir, { recursive: true });
    await writeFile(
      join(rootDir, "package.json"),
      JSON.stringify({
        name: "bb-plugin-review",
        version: "0.1.0",
        bb: {
          name: "Review fixture",
          description: "Project settings fixture.",
          branding: { icon: "Zap" },
          server: "./server.ts",
        },
      }),
    );
    await writeFile(
      join(rootDir, "server.ts"),
      `
        export default function plugin(bb: any) {
          (globalThis as any).__projectSettings = bb.settings.define({
            reviewPrompt: {
              type: "string",
              label: "Review prompt",
              default: "Review the diff.",
              experimental_projectScope: true,
            },
            autoReview: {
              type: "boolean",
              label: "Review automatically",
              default: false,
              experimental_projectScope: true,
            },
            apiKey: { type: "string", label: "API key", secret: true },
            globalOnly: { type: "string", label: "Global only" },
          });
        }
      `,
    );
    expect((await service.installPath(rootDir)).status).toBe("running");
    app = new Hono();
    registerPluginRoutes(
      app,
      { config: { serverPort: 3334 }, db },
      service,
      createPluginInstallJobs({ notifyChanged: () => {} }),
      createPluginUpdateJobs({ notifyChanged: () => {} }),
    );
  });

  afterEach(async () => {
    await service.stop();
    await rm(workDir, { recursive: true, force: true });
    delete (globalThis as Record<string, unknown>).__projectSettings;
  });

  async function putProject(projectId: string, values: unknown) {
    return app.request(
      `/plugins/review/settings?projectId=${encodeURIComponent(projectId)}`,
      {
        method: "PUT",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ values }),
      },
    );
  }

  it("serves a project's view of only its project-scoped settings", async () => {
    const got = await app.request("/plugins/review/settings?projectId=proj_a");
    expect(got.status).toBe(200);
    expect(await got.json()).toEqual({
      ok: true,
      schema: {
        reviewPrompt: {
          type: "string",
          label: "Review prompt",
          default: "Review the diff.",
          experimental_projectScope: true,
        },
        autoReview: {
          type: "boolean",
          label: "Review automatically",
          default: false,
          experimental_projectScope: true,
        },
      },
      values: { reviewPrompt: "Review the diff.", autoReview: false },
      projectOverrides: [],
    });
    const list = service.list();
    expect(list.find((plugin) => plugin.id === "review")).toMatchObject({
      hasProjectSettings: true,
    });
  });

  it("overrides the global value for one project only, and clears back to it", async () => {
    const put = await putProject("proj_a", { reviewPrompt: "Check SQL." });
    expect(put.status).toBe(200);
    expect(await put.json()).toMatchObject({
      values: { reviewPrompt: "Check SQL.", autoReview: false },
      projectOverrides: ["reviewPrompt"],
    });
    await handle().experimental_setForProject("proj_b", { autoReview: true });

    expect(await handle().experimental_getForProject("proj_a")).toMatchObject({
      reviewPrompt: "Check SQL.",
      autoReview: false,
    });
    expect(await handle().experimental_getForProject("proj_b")).toMatchObject({
      reviewPrompt: "Review the diff.",
      autoReview: true,
    });
    expect(await handle().get()).toMatchObject({
      reviewPrompt: "Review the diff.",
      autoReview: false,
    });
    expect(getPluginSettingsValues(db, "review")).toEqual({
      "@project/proj_a/reviewPrompt": JSON.stringify("Check SQL."),
      "@project/proj_b/autoReview": "true",
    });

    const cleared = await putProject("proj_a", { reviewPrompt: null });
    expect(await cleared.json()).toMatchObject({
      values: { reviewPrompt: "Review the diff." },
      projectOverrides: [],
    });
  });

  it("follows a global change where the project sets nothing", async () => {
    await service.updateSettings("review", { reviewPrompt: "Be brief." });
    expect(await handle().experimental_getForProject("proj_a")).toMatchObject({
      reviewPrompt: "Be brief.",
    });
  });

  it.each([
    ["a setting that is not project-scoped", { globalOnly: "x" }],
    ["a secret", { apiKey: "x" }],
    ["a wrong value type", { autoReview: "yes" }],
    ["an unknown key", { bogus: 1 }],
  ])("refuses %s with a 400", async (_, values) => {
    const put = await putProject("proj_a", values);
    expect(put.status).toBe(400);
    expect(getPluginSettingsValues(db, "review")).toEqual({});
  });

  it("refuses an empty project id", async () => {
    const got = await app.request("/plugins/review/settings?projectId=");
    expect(got.status).toBe(400);
    await expect(
      handle().experimental_setForProject("", { autoReview: true }),
    ).rejects.toThrow("projectId must be a non-empty string");
  });
});
