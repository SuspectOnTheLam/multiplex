// @vitest-environment jsdom

import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { PluginSettingsSectionProps } from "@get-bb/plugin-sdk";
import { createQueryClientTestHarness } from "@/test/queryClientTestHarness";
import {
  resetPluginSlotStoreForTest,
  setPluginSlotRegistrations,
} from "@/lib/plugin-slots";
import {
  makeInstalledPlugin,
  makePluginRegistrationSet,
} from "@/test/fixtures/plugins";
import { PluginProjectSettings } from "./PluginProjectSettings";

interface RecordedRequest {
  url: string;
  method: string;
  body: unknown;
}

function jsonOk(body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status: 200,
    headers: { "content-type": "application/json" },
  });
}

const REVIEW_SCHEMA = {
  autoReview: {
    type: "boolean",
    label: "Review automatically",
    default: false,
    experimental_projectScope: true,
  },
};

function stubServer(options: { overridden: boolean }) {
  const requests: RecordedRequest[] = [];
  let overridden = options.overridden;
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: string | URL | Request, init?: RequestInit) => {
      const url = String(input instanceof Request ? input.url : input);
      const method = init?.method ?? "GET";
      const body =
        init?.body === undefined ? null : JSON.parse(String(init.body));
      requests.push({ url, method, body });
      if (url.includes("/api/v1/plugins/review/settings")) {
        if (method === "PUT") {
          const values = (body as { values: Record<string, unknown> }).values;
          overridden = values.autoReview !== null;
        }
        return jsonOk({
          ok: true,
          schema: REVIEW_SCHEMA,
          values: { autoReview: overridden },
          projectOverrides: overridden ? ["autoReview"] : [],
        });
      }
      if (url.endsWith("/api/v1/plugins")) {
        return jsonOk({
          plugins: [
            makeInstalledPlugin({
              id: "review",
              name: "Review",
              hasSettings: true,
              hasProjectSettings: true,
            }),
            makeInstalledPlugin({ id: "other", name: "Other" }),
          ],
        });
      }
      return new Response("not found", { status: 404 });
    }),
  );
  return requests;
}

afterEach(() => {
  cleanup();
  resetPluginSlotStoreForTest();
  vi.unstubAllGlobals();
});

describe("PluginProjectSettings", () => {
  it("edits a plugin's project-scoped setting for this project only", async () => {
    const requests = stubServer({ overridden: false });
    const { wrapper } = createQueryClientTestHarness();
    render(<PluginProjectSettings projectId="proj_1" />, { wrapper });

    const toggle = await screen.findByRole("switch", {
      name: "Review automatically",
    });
    expect(screen.getByRole("region", { name: "Review" })).toBeTruthy();
    expect(screen.queryByRole("region", { name: "Other" })).toBeNull();
    expect(screen.getByText("Same as the global value")).toBeTruthy();

    fireEvent.click(toggle);
    await waitFor(() =>
      expect(
        requests.find((request) => request.method === "PUT"),
      ).toMatchObject({
        url: expect.stringContaining(
          "/api/v1/plugins/review/settings?projectId=proj_1",
        ),
        body: { values: { autoReview: true } },
      }),
    );
    const reset = await screen.findByRole("button", {
      name: "Use the global value",
    });
    fireEvent.click(reset);
    await waitFor(() =>
      expect(
        requests.filter((request) => request.method === "PUT").at(-1)?.body,
      ).toEqual({ values: { autoReview: null } }),
    );
  });

  it("renders a plugin's project page section with the project id", async () => {
    stubServer({ overridden: false });
    function ProjectSection({
      experimental_projectId,
    }: PluginSettingsSectionProps) {
      return <p>{`section for ${experimental_projectId}`}</p>;
    }
    setPluginSlotRegistrations(
      "other",
      makePluginRegistrationSet({
        settingsSections: [
          {
            id: "repo",
            experimental_page: "project",
            component: ProjectSection,
          },
        ],
      }),
    );
    const { wrapper } = createQueryClientTestHarness();
    render(<PluginProjectSettings projectId="proj_9" />, { wrapper });
    expect(await screen.findByText("section for proj_9")).toBeTruthy();
    expect(screen.getByRole("region", { name: "Other" })).toBeTruthy();
  });
});
