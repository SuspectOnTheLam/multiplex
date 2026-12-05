import { z } from "zod";

export const AI_PROVIDERS = [
  "openai",
  "anthropic",
  "openrouter",
  "openai-compatible",
] as const;
export type AiProvider = (typeof AI_PROVIDERS)[number];

export const PROVIDER_LABELS: Record<AiProvider, string> = {
  openai: "OpenAI",
  anthropic: "Anthropic",
  openrouter: "OpenRouter",
  "openai-compatible": "OpenAI-compatible",
};

export function isAiProvider(value: string): value is AiProvider {
  return (AI_PROVIDERS as readonly string[]).includes(value);
}

interface ProviderDefaults {
  baseUrl: string | null;
  model: string | null;
  transcribeModel: string | null;
  envKey: string | null;
  keyRequired: boolean;
}

const DEFAULTS: Record<AiProvider, ProviderDefaults> = {
  openai: {
    baseUrl: "https://api.openai.com/v1",
    model: "gpt-5-mini",
    transcribeModel: "gpt-4o-mini-transcribe",
    envKey: "OPENAI_API_KEY",
    keyRequired: true,
  },
  anthropic: {
    baseUrl: "https://api.anthropic.com/v1",
    model: "claude-haiku-5-5",
    transcribeModel: null,
    envKey: "ANTHROPIC_API_KEY",
    keyRequired: true,
  },
  openrouter: {
    baseUrl: "https://openrouter.ai/api/v1",
    model: "openai/gpt-5-mini",
    transcribeModel: null,
    envKey: "OPENROUTER_API_KEY",
    keyRequired: true,
  },
  "openai-compatible": {
    baseUrl: null,
    model: null,
    transcribeModel: null,
    envKey: null,
    keyRequired: false,
  },
};

const ANTHROPIC_VERSION = "2023-06-01";
const ANTHROPIC_MAX_TOKENS = 4_096;
const ERROR_BODY_MAX_CHARS = 300;

export function defaultModel(provider: AiProvider): string | null {
  return DEFAULTS[provider].model;
}

export function envKeyName(provider: AiProvider): string | null {
  return DEFAULTS[provider].envKey;
}

export interface ProviderSettings {
  provider: string;
  apiKey: string | undefined;
  model: string | undefined;
  baseUrl: string | undefined;
}

export interface ProviderConfig {
  provider: AiProvider;
  baseUrl: string;
  apiKey: string | null;
  keySource: "settings" | "environment";
  model: string;
  transcribeModel: string | null;
}

export type ProviderResolution =
  | { kind: "ok"; config: ProviderConfig }
  | { kind: "unconfigured"; provider: AiProvider; message: string };

function trimmed(value: string | undefined): string | null {
  const next = value?.trim() ?? "";
  return next.length > 0 ? next : null;
}

function setupHint(provider: AiProvider): string {
  const label = PROVIDER_LABELS[provider];
  const envKey = DEFAULTS[provider].envKey;
  const env = envKey === null ? "" : `, or set ${envKey} for the server`;
  return `Add your ${label} API key in Settings → Plugins → AI helpers${env}`;
}

function normalizeBaseUrl(value: string): string | null {
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return null;
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return null;
  if (url.username.length > 0 || url.password.length > 0) return null;
  return url.href.replace(/\/+$/, "");
}

export function resolveProviderConfig(
  settings: ProviderSettings,
  env: NodeJS.ProcessEnv,
): ProviderResolution {
  const provider: AiProvider = isAiProvider(settings.provider)
    ? settings.provider
    : "openai";
  const defaults = DEFAULTS[provider];
  const settingsKey = trimmed(settings.apiKey);
  const envKey =
    defaults.envKey === null ? null : trimmed(env[defaults.envKey]);
  const apiKey = settingsKey ?? envKey;
  if (apiKey === null && defaults.keyRequired) {
    return { kind: "unconfigured", provider, message: setupHint(provider) };
  }
  const rawBaseUrl =
    provider === "openai-compatible"
      ? trimmed(settings.baseUrl)
      : defaults.baseUrl;
  const baseUrl = rawBaseUrl === null ? null : normalizeBaseUrl(rawBaseUrl);
  if (baseUrl === null) {
    return {
      kind: "unconfigured",
      provider,
      message:
        "Set the base URL of your OpenAI-compatible API in Settings → Plugins → AI helpers",
    };
  }
  const model = trimmed(settings.model) ?? defaults.model;
  if (model === null) {
    return {
      kind: "unconfigured",
      provider,
      message:
        "Set the model for your OpenAI-compatible API in Settings → Plugins → AI helpers",
    };
  }
  return {
    kind: "ok",
    config: {
      provider,
      baseUrl,
      apiKey,
      keySource: settingsKey !== null ? "settings" : "environment",
      model,
      transcribeModel: defaults.transcribeModel,
    },
  };
}

const openAiChatResponseSchema = z.object({
  choices: z
    .array(
      z.object({
        message: z.object({ content: z.string().nullable() }),
      }),
    )
    .min(1),
});

const anthropicResponseSchema = z.object({
  content: z.array(
    z.union([
      z.object({ type: z.literal("text"), text: z.string() }),
      z.object({ type: z.string() }),
    ]),
  ),
  stop_reason: z.string().nullable().optional(),
});

const transcriptionResponseSchema = z.object({ text: z.string() });

const providerErrorSchema = z.object({
  error: z.union([z.object({ message: z.string() }), z.string()]),
});

async function failure(
  config: ProviderConfig,
  response: Response,
): Promise<Error> {
  const label = PROVIDER_LABELS[config.provider];
  if (response.status === 401 || response.status === 403) {
    await response.body?.cancel().catch(() => undefined);
    return new Error(
      `${label} rejected the API key (HTTP ${response.status}). ${setupHint(config.provider)}`,
    );
  }
  if (response.status === 429) {
    await response.body?.cancel().catch(() => undefined);
    return new Error(
      `${label} is rate limiting this key or the account is out of credit (HTTP 429)`,
    );
  }
  let detail = "";
  try {
    const parsed = providerErrorSchema.safeParse(
      JSON.parse(await response.text()),
    );
    if (parsed.success) {
      detail =
        typeof parsed.data.error === "string"
          ? parsed.data.error
          : parsed.data.error.message;
    }
  } catch {
    detail = "";
  }
  const suffix =
    detail.length > 0 ? `: ${detail.slice(0, ERROR_BODY_MAX_CHARS)}` : "";
  return new Error(`${label} answered HTTP ${response.status}${suffix}`);
}

async function send(
  config: ProviderConfig,
  fetchImpl: typeof fetch,
  url: string,
  init: RequestInit,
): Promise<Response> {
  try {
    return await fetchImpl(url, { ...init, redirect: "error" });
  } catch (error) {
    if (init.signal?.aborted) throw init.signal.reason ?? error;
    const message = error instanceof Error ? error.message : String(error);
    throw new Error(
      `Couldn't reach ${PROVIDER_LABELS[config.provider]} at ${new URL(url).host}: ${message}`,
    );
  }
}

function openAiHeaders(config: ProviderConfig): Record<string, string> {
  return config.apiKey === null
    ? {}
    : { authorization: `Bearer ${config.apiKey}` };
}

export async function completeWithProvider(args: {
  config: ProviderConfig;
  prompt: string;
  fetch: typeof fetch;
  signal: AbortSignal;
}): Promise<string> {
  const { config } = args;
  if (config.provider === "anthropic") {
    const body: Record<string, unknown> = {
      model: config.model,
      max_tokens: ANTHROPIC_MAX_TOKENS,
      messages: [{ role: "user", content: args.prompt }],
    };
    if (config.model === DEFAULTS.anthropic.model) {
      body.output_config = { effort: "low" };
    }
    const response = await send(
      config,
      args.fetch,
      `${config.baseUrl}/messages`,
      {
        method: "POST",
        headers: {
          "content-type": "application/json",
          "anthropic-version": ANTHROPIC_VERSION,
          ...(config.apiKey === null ? {} : { "x-api-key": config.apiKey }),
        },
        body: JSON.stringify(body),
        signal: args.signal,
      },
    );
    if (!response.ok) throw await failure(config, response);
    const parsed = anthropicResponseSchema.safeParse(await response.json());
    if (!parsed.success) {
      throw new Error(
        "Anthropic returned a reply Multiplex doesn't understand",
      );
    }
    if (parsed.data.stop_reason === "refusal") {
      throw new Error("Anthropic declined this request");
    }
    const text = parsed.data.content
      .map((block) => ("text" in block ? block.text : ""))
      .join("");
    if (text.trim().length === 0) throw new Error("Anthropic returned no text");
    return text;
  }

  const response = await send(
    config,
    args.fetch,
    `${config.baseUrl}/chat/completions`,
    {
      method: "POST",
      headers: {
        "content-type": "application/json",
        ...openAiHeaders(config),
      },
      body: JSON.stringify({
        model: config.model,
        messages: [{ role: "user", content: args.prompt }],
      }),
      signal: args.signal,
    },
  );
  if (!response.ok) throw await failure(config, response);
  const parsed = openAiChatResponseSchema.safeParse(await response.json());
  const text = parsed.success ? parsed.data.choices[0]?.message.content : null;
  if (text === null || text === undefined || text.trim().length === 0) {
    throw new Error(
      `${PROVIDER_LABELS[config.provider]} returned no text for this request`,
    );
  }
  return text;
}

export async function transcribeWithProvider(args: {
  config: ProviderConfig;
  audio: File;
  format: string;
  hint: string | null;
  fetch: typeof fetch;
  signal: AbortSignal;
}): Promise<string> {
  const { config } = args;
  if (config.transcribeModel === null) {
    throw new Error(
      `${PROVIDER_LABELS[config.provider]} can't transcribe voice input here; pick an OpenAI key for voice, or another voice service in Settings → AI services`,
    );
  }
  const form = new FormData();
  form.set(
    "file",
    args.audio,
    args.audio.name.length > 0 ? args.audio.name : `voice.${args.format}`,
  );
  form.set("model", config.transcribeModel);
  form.set("response_format", "json");
  if (args.hint !== null && args.hint.trim().length > 0) {
    form.set("prompt", args.hint);
  }
  const response = await send(
    config,
    args.fetch,
    `${config.baseUrl}/audio/transcriptions`,
    {
      method: "POST",
      headers: openAiHeaders(config),
      body: form,
      signal: args.signal,
    },
  );
  if (!response.ok) throw await failure(config, response);
  const parsed = transcriptionResponseSchema.safeParse(await response.json());
  if (!parsed.success) {
    throw new Error(
      `${PROVIDER_LABELS[config.provider]} returned a transcription Multiplex doesn't understand`,
    );
  }
  return parsed.data.text;
}
