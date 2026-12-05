import { describe, expect, it } from "vitest";
import { createFakePluginHost } from "@get-bb/plugin-sdk/testing";
import {
  AI_OFF_MESSAGE,
  TRANSCRIBE_MAX_BYTES,
  audioFormat,
  createBbAiPlugin,
} from "./server.js";
import { resolveProviderConfig } from "./providers.js";

interface Call {
  url: string;
  init: RequestInit;
}

function jsonResponse(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

async function setup(options: {
  settings?: Record<string, string>;
  env?: Record<string, string>;
  enabled?: boolean;
  respond?: (call: Call) => Response;
}) {
  const calls: Call[] = [];
  const fakeFetch: typeof fetch = async (input, init) => {
    const call = { url: String(input), init: init ?? {} };
    calls.push(call);
    return (
      options.respond?.(call) ??
      jsonResponse(200, { choices: [{ message: { content: "A title" } }] })
    );
  };
  const plugin = createBbAiPlugin({
    fetch: fakeFetch,
    env: options.env ?? {},
  });
  const host = createFakePluginHost({
    pluginId: "bb-ai",
    ...(options.settings === undefined ? {} : { settings: options.settings }),
  });
  if (options.enabled !== undefined) {
    await host.bb.storage.kv.set("enabled", options.enabled);
  }
  await plugin(host.bb);
  const [service] = host.harness.registrations.aiServiceRegistrations;
  if (
    service?.complete === undefined ||
    service.transcribe === undefined ||
    service.status === undefined
  ) {
    throw new Error("bb-ai did not register its service");
  }
  return {
    host,
    plugin,
    calls,
    service,
    complete: service.complete,
    transcribe: service.transcribe,
    status: service.status,
  };
}

const signal = new AbortController().signal;

describe("bring-your-own-key AI service", () => {
  it("keeps the Multiplex service id and shows a setup hint without a key", async () => {
    const { service, status, complete, calls } = await setup({});
    expect(service.id).toBe("bb");
    expect(service.displayName).toBe("Your API key");
    const current = await status();
    expect(current.ready).toBe(false);
    expect(current.ready === false && current.message).toContain(
      "Add your OpenAI API key",
    );
    await expect(complete("Write a title", { signal })).rejects.toThrow(
      "Add your OpenAI API key",
    );
    expect(calls).toEqual([]);
  });

  it("never contacts a hosted gateway", async () => {
    const { complete, calls } = await setup({
      settings: { apiKey: "sk-test" },
    });
    await complete("Write a title", { signal });
    expect(calls.map((call) => new URL(call.url).host)).toEqual([
      "api.openai.com",
    ]);
    expect(calls.some((call) => call.url.includes("getbb.app"))).toBe(false);
  });

  it("completes with the user's OpenAI key", async () => {
    const { status, complete, calls } = await setup({
      settings: { apiKey: "sk-test" },
    });
    await expect(status()).resolves.toEqual({ ready: true });
    await expect(complete("Write a title", { signal })).resolves.toBe(
      "A title",
    );
    expect(calls[0]?.url).toBe("https://api.openai.com/v1/chat/completions");
    const headers = calls[0]?.init.headers as Record<string, string>;
    expect(headers.authorization).toBe("Bearer sk-test");
    expect(JSON.parse(String(calls[0]?.init.body))).toEqual({
      model: "gpt-5-mini",
      messages: [{ role: "user", content: "Write a title" }],
    });
  });

  it("falls back to the provider's environment key", async () => {
    const { host, complete, calls } = await setup({
      settings: { provider: "anthropic" },
      env: { ANTHROPIC_API_KEY: "sk-ant-env" },
      respond: () =>
        jsonResponse(200, {
          content: [{ type: "text", text: "Fix login" }],
          stop_reason: "end_turn",
        }),
    });
    await expect(complete("Write a title", { signal })).resolves.toBe(
      "Fix login",
    );
    expect(calls[0]?.url).toBe("https://api.anthropic.com/v1/messages");
    const headers = calls[0]?.init.headers as Record<string, string>;
    expect(headers["x-api-key"]).toBe("sk-ant-env");
    expect(headers["anthropic-version"]).toBe("2023-06-01");
    await expect(
      host.harness.behavior.callRpc("overview", null),
    ).resolves.toEqual({
      enabled: true,
      provider: {
        state: "configured",
        provider: "anthropic",
        model: "claude-haiku-5-5",
        keySource: "environment",
        voice: false,
      },
      status: { ready: true },
    });
  });

  it("uses an OpenAI-compatible base URL without a key", async () => {
    const { complete, calls } = await setup({
      settings: {
        provider: "openai-compatible",
        baseUrl: "http://localhost:11434/v1/",
        model: "llama3.2",
      },
    });
    await complete("Write a title", { signal });
    expect(calls[0]?.url).toBe("http://localhost:11434/v1/chat/completions");
    expect(
      (calls[0]?.init.headers as Record<string, string>).authorization,
    ).toBeUndefined();
  });

  it("explains a rejected key without echoing it", async () => {
    const { complete } = await setup({
      settings: { apiKey: "sk-secret-value" },
      respond: () =>
        jsonResponse(401, { error: { message: "Incorrect API key" } }),
    });
    const error: unknown = await complete("Write a title", { signal }).then(
      () => null,
      (caught: unknown) => caught,
    );
    if (!(error instanceof Error)) throw new Error("expected a rejection");
    expect(error.message).toContain("OpenAI rejected the API key (HTTP 401)");
    expect(error.message).not.toContain("sk-secret-value");
  });

  it("reports provider errors with their message", async () => {
    const { complete } = await setup({
      settings: { apiKey: "sk-test" },
      respond: () =>
        jsonResponse(400, { error: { message: "model not found" } }),
    });
    await expect(complete("Write a title", { signal })).rejects.toThrow(
      "OpenAI answered HTTP 400: model not found",
    );
  });

  it("transcribes with OpenAI and refuses on providers without voice", async () => {
    const openai = await setup({
      settings: { apiKey: "sk-test" },
      respond: () => jsonResponse(200, { text: "hello world" }),
    });
    const audio = new File([new Uint8Array([1, 2, 3])], "voice.webm", {
      type: "audio/webm",
    });
    await expect(
      openai.transcribe(audio, { signal, hint: "Multiplex, Multiplex" }),
    ).resolves.toBe("hello world");
    expect(openai.calls[0]?.url).toBe(
      "https://api.openai.com/v1/audio/transcriptions",
    );
    const form = openai.calls[0]?.init.body as FormData;
    expect(form.get("model")).toBe("gpt-4o-mini-transcribe");
    expect(form.get("prompt")).toBe("Multiplex, Multiplex");

    const anthropic = await setup({
      settings: { provider: "anthropic", apiKey: "sk-ant" },
    });
    await expect(
      anthropic.transcribe(audio, { signal, hint: null }),
    ).rejects.toThrow("Anthropic can't transcribe voice input");
    expect(anthropic.calls).toEqual([]);
  });

  it("refuses oversized and unknown audio before sending", async () => {
    const { transcribe, calls } = await setup({
      settings: { apiKey: "sk-test" },
    });
    const huge = new File(
      [new Uint8Array(TRANSCRIBE_MAX_BYTES + 1)],
      "voice.webm",
      { type: "audio/webm" },
    );
    await expect(transcribe(huge, { signal, hint: null })).rejects.toThrow(
      "too large",
    );
    const odd = new File([new Uint8Array([1])], "voice.xyz", {
      type: "application/x-unknown",
    });
    await expect(transcribe(odd, { signal, hint: null })).rejects.toThrow(
      "Can't transcribe",
    );
    expect(calls).toEqual([]);
  });
});

describe("on/off preference", () => {
  it("keeps a saved opt-out and sends nothing while off", async () => {
    const { status, complete, calls } = await setup({
      enabled: false,
      settings: { apiKey: "sk-test" },
    });
    await expect(status()).resolves.toEqual({
      ready: false,
      message: AI_OFF_MESSAGE,
    });
    await expect(complete("Write a title", { signal })).rejects.toThrow(
      AI_OFF_MESSAGE,
    );
    expect(calls).toEqual([]);
  });

  it("turns on and off from the CLI and keeps the choice across reloads", async () => {
    const { host, plugin } = await setup({
      enabled: false,
      settings: { apiKey: "sk-test" },
    });
    const on = await host.harness.behavior.runCli(["on", "--json"]);
    expect(on.exitCode).toBe(0);
    expect(JSON.parse(on.stdout)).toMatchObject({
      enabled: true,
      status: { ready: true },
    });
    const reloaded = await host.harness.lifecycle.reload(plugin);
    const [service] = reloaded.harness.registrations.aiServiceRegistrations;
    await expect(service?.status?.()).resolves.toEqual({ ready: true });
    const off = await reloaded.harness.behavior.runCli(["off"]);
    expect(off.stdout).toContain("AI helpers are off");
    await expect(service?.status?.()).resolves.toEqual({
      ready: false,
      message: AI_OFF_MESSAGE,
    });
  });

  it("refuses to be turned on by another plugin", async () => {
    const { host } = await setup({ enabled: false });
    await expect(
      host.harness.behavior.callRpc(
        "setEnabled",
        { enabled: true },
        { experimental_caller: { kind: "plugin", pluginId: "sneaky" } },
      ),
    ).rejects.toThrow("only you can turn the AI helpers on or off");
  });

  it("prints the provider and a setup hint in `multiplex ai status`", async () => {
    const { host } = await setup({});
    const result = await host.harness.behavior.runCli(["status"]);
    expect(result.stdout).toContain("Provider: OpenAI (no API key yet)");
    expect(result.stdout).toContain("Not ready: Add your OpenAI API key");
  });

  it("says usage is billed by the provider", async () => {
    const { host } = await setup({ settings: { apiKey: "sk-test" } });
    const result = await host.harness.behavior.runCli(["usage"]);
    expect(result.exitCode).not.toBe(0);
    expect(result.stderr).toContain("no hosted credits");
  });
});

describe("resolveProviderConfig", () => {
  it("prefers the settings key over the environment", () => {
    const resolved = resolveProviderConfig(
      {
        provider: "openrouter",
        apiKey: " sk-or ",
        model: undefined,
        baseUrl: undefined,
      },
      { OPENROUTER_API_KEY: "sk-env" },
    );
    expect(resolved).toMatchObject({
      kind: "ok",
      config: {
        apiKey: "sk-or",
        keySource: "settings",
        model: "openai/gpt-5-mini",
      },
    });
  });

  it("needs a base URL and model for OpenAI-compatible", () => {
    expect(
      resolveProviderConfig(
        {
          provider: "openai-compatible",
          apiKey: undefined,
          model: "m",
          baseUrl: "ftp://nope",
        },
        {},
      ),
    ).toMatchObject({ kind: "unconfigured" });
    expect(
      resolveProviderConfig(
        {
          provider: "openai-compatible",
          apiKey: undefined,
          model: undefined,
          baseUrl: "http://localhost:1234/v1",
        },
        {},
      ),
    ).toMatchObject({ kind: "unconfigured" });
  });
});

describe("audioFormat", () => {
  it("reads the MIME type, then the extension", () => {
    expect(
      audioFormat(new File([], "a", { type: "audio/webm;codecs=opus" })),
    ).toBe("webm");
    expect(audioFormat(new File([], "a.m4a"))).toBe("m4a");
    expect(audioFormat(new File([], "a.txt"))).toBeNull();
  });
});
