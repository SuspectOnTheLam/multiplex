// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { TooltipProvider } from "@bb/shared-ui/tooltip";
import { makeHost } from "@bb/test-helpers/domain-fixtures";
import { afterEach, describe, expect, it, vi } from "vitest";
import { hostsQueryOptions } from "@/hooks/queries/host-queries";
import {
  updatePluginSettings,
  usePluginSettingsView,
} from "@/hooks/queries/plugin-settings-queries";
import {
  AI_KEY_PROVIDERS,
  ONBOARDING_STEPS,
  STEP_COPY,
  TELEMETRY_HOST,
  TELEMETRY_NOTICE,
  aiKeySettingsUpdate,
  type AiKeyDraft,
} from "./onboarding-model";
import { AiKeyStep, TelemetryNotice } from "./OnboardingViews";
import { OnboardingFlow } from "./OnboardingFlow";

vi.mock("@/lib/sdk", () => ({
  sdk: new Proxy(
    {},
    {
      get: () =>
        new Proxy({}, { get: () => () => new Promise<never>(() => {}) }),
    },
  ),
}));
vi.mock("@/hooks/useRealtimeSubscription", async (importOriginal) => {
  const actual = await importOriginal<Record<string, unknown>>();
  return Object.fromEntries(
    Object.keys(actual).map((name) => [name, () => undefined]),
  );
});
vi.mock("./onboarding-telemetry", () => ({ recordTelemetryEvent: vi.fn() }));
vi.mock("@/hooks/useQuickCreateProject", () => ({
  useQuickCreateProjectController: () => ({
    projectPathDialog: { target: null, onOpenChange: () => undefined },
    isCreating: false,
    platform: null,
    hostId: null,
    hostName: null,
    hosts: [],
    submitProjectPath: () => undefined,
    openObservedCreateDialog: () => undefined,
  }),
}));
vi.mock("@/components/dialogs/ProjectPathDialog", () => ({
  ProjectPathDialog: () => null,
}));
vi.mock("@/hooks/queries/plugin-settings-queries", async (importOriginal) => {
  const actual =
    await importOriginal<
      typeof import("@/hooks/queries/plugin-settings-queries")
    >();
  return {
    ...actual,
    usePluginList: () => ({
      data: { plugins: [{ id: "bb-ai", enabled: true }] },
      isPending: false,
    }),
    usePluginSettingsView: vi.fn(),
    updatePluginSettings: vi.fn(async () => ({
      schema: {},
      values: { provider: "anthropic", apiKey: { set: true } },
    })),
  };
});

afterEach(() => {
  cleanup();
  vi.clearAllMocks();
});

describe("Multiplex first-run copy", () => {
  it("asks for an AI key right after the agent step", () => {
    expect(ONBOARDING_STEPS.map((step) => step.id)).toEqual([
      "agent",
      "ai",
      "projects",
      "plugins",
      "devices",
    ]);
    expect(STEP_COPY.ai.title).toBe("Bring your own AI key");
    expect(STEP_COPY.ai.description).toContain("billed to your account");
  });

  it("presents Multiplex, never bb, as the product", () => {
    for (const copy of Object.values(STEP_COPY)) {
      const text = `${copy.title} ${copy.description} ${copy.primaryLabel}`;
      expect(text).not.toMatch(/\bbb\b/iu);
      expect(text).not.toMatch(/getbb\.app|credits?\b/iu);
    }
    expect(STEP_COPY.devices.primaryLabel).toBe("Start using Multiplex");
    expect(STEP_COPY.plugins.title).toBe("Make Multiplex yours");
  });

  it("says where anonymous usage data goes", () => {
    expect(TELEMETRY_HOST).toBe("api.multiplex.build");
    expect(TELEMETRY_NOTICE.description).toContain("api.multiplex.build");
    expect(TELEMETRY_NOTICE.description).toContain(
      "Settings > General > Privacy & diagnostics",
    );
  });
});

describe("aiKeySettingsUpdate", () => {
  const draft = (overrides: Partial<AiKeyDraft>): AiKeyDraft => ({
    provider: "openai",
    apiKey: "",
    baseUrl: "",
    ...overrides,
  });

  it("writes nothing when the key is left empty, so continuing skips", () => {
    expect(aiKeySettingsUpdate(draft({ apiKey: "   " }))).toBeNull();
  });

  it("saves the provider with a trimmed key", () => {
    expect(
      aiKeySettingsUpdate(draft({ provider: "anthropic", apiKey: " sk-1 " })),
    ).toEqual({ provider: "anthropic", apiKey: "sk-1" });
  });

  it("lets an OpenAI-compatible server be saved with only a base URL", () => {
    expect(
      aiKeySettingsUpdate(
        draft({
          provider: "openai-compatible",
          baseUrl: "http://localhost:11434/v1",
        }),
      ),
    ).toEqual({
      provider: "openai-compatible",
      baseUrl: "http://localhost:11434/v1",
    });
    expect(
      aiKeySettingsUpdate(
        draft({ provider: "openai", baseUrl: "http://localhost:11434/v1" }),
      ),
    ).toBeNull();
  });
});

describe("TelemetryNotice", () => {
  it("is an opt-out switch that names the destination", () => {
    const onEnabledChange = vi.fn();
    render(
      <TelemetryNotice
        enabled
        disabled={false}
        onEnabledChange={onEnabledChange}
      />,
    );

    const toggle = screen.getByRole("switch", {
      name: "Share anonymous usage data",
    });
    expect(toggle.getAttribute("aria-checked")).toBe("true");
    expect(screen.getByText(/api\.multiplex\.build/u)).toBeTruthy();

    fireEvent.click(toggle);

    expect(onEnabledChange).toHaveBeenCalledExactlyOnceWith(false);
  });
});

describe("AiKeyStep", () => {
  function renderStep(draft: AiKeyDraft, keySaved = false) {
    const onDraftChange = vi.fn();
    render(
      <AiKeyStep
        draft={draft}
        status={{
          kind: "ready",
          keySaved,
          savedProvider: keySaved ? "OpenAI" : null,
        }}
        onDraftChange={onDraftChange}
      />,
    );
    return onDraftChange;
  }

  it("offers every bring-your-own provider and marks the chosen one", () => {
    const onDraftChange = renderStep({
      provider: "openai",
      apiKey: "",
      baseUrl: "",
    });

    const radios = screen.getAllByRole("radio");
    expect(radios.map((radio) => radio.textContent)).toEqual(
      AI_KEY_PROVIDERS.map((provider) => provider.label),
    );
    expect(
      screen
        .getByRole("radio", { name: "OpenAI" })
        .getAttribute("aria-checked"),
    ).toBe("true");

    fireEvent.click(screen.getByRole("radio", { name: "Anthropic" }));

    expect(onDraftChange).toHaveBeenCalledExactlyOnceWith({
      provider: "anthropic",
      apiKey: "",
      baseUrl: "",
    });
    expect(screen.queryByRole("textbox", { name: "Base URL" })).toBeNull();
  });

  it("asks for a base URL only for OpenAI-compatible servers", () => {
    renderStep({ provider: "openai-compatible", apiKey: "", baseUrl: "" });

    expect(screen.getByLabelText("Base URL")).toBeTruthy();
  });

  it("says when a key is already saved", () => {
    renderStep({ provider: "openai", apiKey: "", baseUrl: "" }, true);

    expect(screen.getByText(/A key is already saved for OpenAI/u)).toBeTruthy();
  });

  it("explains how to get the step back when the AI helpers plugin is off", () => {
    render(
      <AiKeyStep
        draft={{ provider: "openai", apiKey: "", baseUrl: "" }}
        status={{ kind: "unavailable" }}
        onDraftChange={vi.fn()}
      />,
    );

    expect(screen.getByText(/The AI helpers plugin is off/u)).toBeTruthy();
    expect(screen.queryByRole("radio")).toBeNull();
  });
});

describe("AI key step in the flow", () => {
  function renderAiStep(values: Record<string, unknown> = {}) {
    vi.mocked(usePluginSettingsView).mockReturnValue({
      data: { schema: {}, values: { provider: "openai", ...values } },
      isPending: false,
    } as unknown as ReturnType<typeof usePluginSettingsView>);
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    queryClient.setQueryData(hostsQueryOptions(false).queryKey, [
      makeHost({ id: "host_1", name: "bee", status: "connected" }),
    ]);
    render(
      <QueryClientProvider client={queryClient}>
        <MemoryRouter>
          <TooltipProvider>
            <OnboardingFlow
              initialStep="ai"
              entry="first_run"
              closing={false}
              onClose={vi.fn()}
            />
          </TooltipProvider>
        </MemoryRouter>
      </QueryClientProvider>,
    );
  }

  it("shows the step second of five in the stepper", () => {
    renderAiStep();

    expect(
      screen.getByRole("heading", { name: "Bring your own AI key" }),
    ).toBeTruthy();
    const steps = screen.getByRole("navigation", { name: "Setup steps" });
    expect(steps.querySelectorAll("button")).toHaveLength(5);
    expect(
      screen
        .getByRole("button", { name: "AI key" })
        .getAttribute("aria-current"),
    ).toBe("step");
  });

  it("saves a pasted key to the AI helpers plugin and moves on to projects", async () => {
    renderAiStep();

    fireEvent.click(screen.getByRole("radio", { name: "Anthropic" }));
    fireEvent.change(screen.getByLabelText("Anthropic API key"), {
      target: { value: "sk-ant-test" },
    });
    fireEvent.click(screen.getByRole("button", { name: /Save and continue/u }));

    await waitFor(() => {
      expect(
        screen.getByRole("heading", { name: "Add your projects" }),
      ).toBeTruthy();
    });
    expect(vi.mocked(updatePluginSettings)).toHaveBeenCalledExactlyOnceWith(
      expect.any(Function),
      "bb-ai",
      { provider: "anthropic", apiKey: "sk-ant-test" },
    );
    expect(
      screen.getByRole("button", { name: "AI key" }).getAttribute("aria-label"),
    ).toBe("AI key");
  });

  it("marks the step skipped when people continue without a key", () => {
    renderAiStep();

    fireEvent.click(screen.getByRole("button", { name: /Continue/u }));

    expect(
      screen.getByRole("heading", { name: "Add your projects" }),
    ).toBeTruthy();
    expect(vi.mocked(updatePluginSettings)).not.toHaveBeenCalled();
    expect(
      screen.getByRole("button", { name: "AI key (skipped)" }),
    ).toBeTruthy();
  });

  it("counts an already saved key as done", () => {
    renderAiStep({ apiKey: { set: true } });

    fireEvent.click(screen.getByRole("button", { name: /Continue/u }));

    expect(screen.getByRole("button", { name: "AI key" })).toBeTruthy();
    expect(vi.mocked(updatePluginSettings)).not.toHaveBeenCalled();
  });
});
