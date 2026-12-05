import {
  cliCommand,
  defineCli,
  defineRpcContract,
  PluginCliError,
  type BbPluginApi,
  type PluginAiServiceStatus,
} from "@get-bb/plugin-sdk";
import { z } from "zod";
import {
  AI_PROVIDERS,
  PROVIDER_LABELS,
  completeWithProvider,
  envKeyName,
  isAiProvider,
  resolveProviderConfig,
  transcribeWithProvider,
  type ProviderConfig,
  type ProviderResolution,
} from "./providers.js";

export const BB_AI_SERVICE_ID = "bb";
const SERVICE_DISPLAY_NAME = "Your API key";
const COMPLETE_TIMEOUT_MS = 7_000;
const TRANSCRIBE_TIMEOUT_MS = 65_000;
export const TRANSCRIBE_MAX_BYTES = 25 * 1024 * 1024;
const ENABLED_KEY = "enabled";
export const AI_OFF_MESSAGE =
  "AI helpers are off. Turn them on with `multiplex ai on`.";

const JSON_OPTION = {
  type: "boolean",
  description: "Emit machine-readable JSON",
} as const;

const AUDIO_FORMATS_BY_MIME: Record<string, string> = {
  "audio/webm": "webm",
  "video/webm": "webm",
  "audio/ogg": "ogg",
  "audio/mp4": "m4a",
  "audio/x-m4a": "m4a",
  "audio/m4a": "m4a",
  "audio/aac": "aac",
  "audio/mpeg": "mp3",
  "audio/mp3": "mp3",
  "audio/wav": "wav",
  "audio/x-wav": "wav",
  "audio/wave": "wav",
  "audio/flac": "flac",
  "audio/x-flac": "flac",
};

const AUDIO_FORMATS_BY_EXTENSION: Record<string, string> = {
  webm: "webm",
  ogg: "ogg",
  oga: "ogg",
  opus: "ogg",
  mp4: "m4a",
  m4a: "m4a",
  aac: "aac",
  mp3: "mp3",
  wav: "wav",
  flac: "flac",
};

export function audioFormat(audio: File): string | null {
  const mime = audio.type.split(";")[0]?.trim().toLowerCase() ?? "";
  const byMime = AUDIO_FORMATS_BY_MIME[mime];
  if (byMime !== undefined) return byMime;
  const extension = audio.name.split(".").pop()?.toLowerCase() ?? "";
  return AUDIO_FORMATS_BY_EXTENSION[extension] ?? null;
}

const statusViewSchema = z.discriminatedUnion("ready", [
  z.object({ ready: z.literal(true) }),
  z.object({ ready: z.literal(false), message: z.string() }),
]);

const overviewSchema = z.object({
  enabled: z.boolean(),
  provider: z.discriminatedUnion("state", [
    z.object({ state: z.literal("unconfigured"), provider: z.string() }),
    z.object({
      state: z.literal("configured"),
      provider: z.string(),
      model: z.string(),
      keySource: z.enum(["settings", "environment"]),
      voice: z.boolean(),
    }),
  ]),
  status: statusViewSchema,
});
export type BbAiOverview = z.infer<typeof overviewSchema>;

export const bbAiRpcContract = defineRpcContract({
  overview: { input: z.null(), output: overviewSchema },
  setEnabled: {
    experimental_description:
      "Turn the AI helpers on or off. While off, they report not ready and send nothing to any AI provider.",
    input: z.object({ enabled: z.boolean() }).strict(),
    output: overviewSchema,
  },
});

const OFF_STATUS: PluginAiServiceStatus = {
  ready: false,
  message: AI_OFF_MESSAGE,
};

export interface BbAiPluginOptions {
  fetch: typeof fetch;
  env: NodeJS.ProcessEnv;
}

function providerLabel(provider: string): string {
  return isAiProvider(provider) ? PROVIDER_LABELS[provider] : provider;
}

export function createBbAiPlugin(
  options: BbAiPluginOptions = {
    fetch: (input, init) => globalThis.fetch(input, init),
    env: process.env,
  },
) {
  return async function plugin(bb: BbPluginApi): Promise<void> {
    const settings = bb.settings.define({
      provider: {
        type: "select",
        label: "Provider",
        description:
          "Which AI provider writes thread titles and commit messages and transcribes voice input. Requests go straight from this computer to the provider, billed to your own account.",
        options: [...AI_PROVIDERS],
        experimental_optionLabels: { ...PROVIDER_LABELS },
        default: "openai",
      },
      apiKey: {
        type: "string",
        label: "API key",
        description:
          "Your key for the provider above. Leave empty to use the server's OPENAI_API_KEY, ANTHROPIC_API_KEY, or OPENROUTER_API_KEY.",
        secret: true,
      },
      model: {
        type: "string",
        label: "Model",
        description:
          "Model for titles and commit messages. Leave empty for the provider's default small model.",
      },
      baseUrl: {
        type: "string",
        label: "Base URL (OpenAI-compatible only)",
        description:
          "API root for an OpenAI-compatible provider, e.g. http://localhost:11434/v1 for Ollama.",
      },
    });

    const stored = z
      .boolean()
      .safeParse(await bb.storage.kv.get<unknown>(ENABLED_KEY));
    let enabled = stored.success ? stored.data : true;

    async function currentConfig(): Promise<ProviderResolution> {
      return resolveProviderConfig(await settings.get(), options.env);
    }

    async function status(): Promise<PluginAiServiceStatus> {
      if (!enabled) return OFF_STATUS;
      const resolved = await currentConfig();
      if (resolved.kind === "unconfigured") {
        return { ready: false, message: resolved.message };
      }
      return { ready: true };
    }

    async function requireConfig(): Promise<ProviderConfig> {
      if (!enabled) throw new Error(AI_OFF_MESSAGE);
      const resolved = await currentConfig();
      if (resolved.kind === "unconfigured") throw new Error(resolved.message);
      return resolved.config;
    }

    async function complete(
      prompt: string,
      signal: AbortSignal,
    ): Promise<string> {
      const config = await requireConfig();
      return completeWithProvider({
        config,
        prompt,
        fetch: options.fetch,
        signal: AbortSignal.any([
          signal,
          AbortSignal.timeout(COMPLETE_TIMEOUT_MS),
        ]),
      });
    }

    async function transcribe(
      audio: File,
      hint: string | null,
      signal: AbortSignal,
    ): Promise<string> {
      const config = await requireConfig();
      if (audio.size > TRANSCRIBE_MAX_BYTES) {
        throw new Error(
          `Recordings over ${TRANSCRIBE_MAX_BYTES / (1024 * 1024)} MB are too large to transcribe`,
        );
      }
      const format = audioFormat(audio);
      if (format === null) {
        throw new Error(
          `Can't transcribe ${audio.type || "this"} audio; use WebM, Ogg, MP4, MP3, WAV, FLAC, or AAC`,
        );
      }
      return transcribeWithProvider({
        config,
        audio,
        format,
        hint,
        fetch: options.fetch,
        signal: AbortSignal.any([
          signal,
          AbortSignal.timeout(TRANSCRIBE_TIMEOUT_MS),
        ]),
      });
    }

    async function overview(): Promise<BbAiOverview> {
      const resolved = await currentConfig();
      const provider: BbAiOverview["provider"] =
        resolved.kind === "unconfigured"
          ? { state: "unconfigured", provider: resolved.provider }
          : {
              state: "configured",
              provider: resolved.config.provider,
              model: resolved.config.model,
              keySource: resolved.config.keySource,
              voice: resolved.config.transcribeModel !== null,
            };
      return {
        enabled,
        provider,
        status: !enabled
          ? OFF_STATUS
          : resolved.kind === "unconfigured"
            ? { ready: false, message: resolved.message }
            : { ready: true },
      };
    }

    async function setEnabled(next: boolean): Promise<BbAiOverview> {
      await bb.storage.kv.set(ENABLED_KEY, next);
      enabled = next;
      return overview();
    }

    bb.experimental_aiServices.register({
      id: BB_AI_SERVICE_ID,
      displayName: SERVICE_DISPLAY_NAME,
      complete: (prompt, { signal }) => complete(prompt, signal),
      transcribe: (audio, { signal, hint }) => transcribe(audio, hint, signal),
      status,
    });

    bb.rpc.register(bbAiRpcContract, {
      overview,
      setEnabled: ({ enabled: next }, context) => {
        if (context.experimental_caller.kind !== "client") {
          throw new Error(
            "only you can turn the AI helpers on or off, with `multiplex ai on|off`",
          );
        }
        return setEnabled(next);
      },
    });

    function describeProvider(view: BbAiOverview): string {
      const label = providerLabel(view.provider.provider);
      if (view.provider.state === "unconfigured") {
        return `Provider: ${label} (no API key yet)`;
      }
      const source =
        view.provider.keySource === "environment" &&
        isAiProvider(view.provider.provider)
          ? `key from ${envKeyName(view.provider.provider) ?? "the environment"}`
          : "key from settings";
      return `Provider: ${label}, model ${view.provider.model} (${source})`;
    }

    bb.cli.register(
      defineCli({
        name: "ai",
        summary:
          "Manage the AI helpers for titles, commit messages, and voice input (your own API key)",
        description: `The AI helpers write thread titles and commit messages and transcribe voice input with your own provider key (OpenAI, Anthropic, OpenRouter, or any OpenAI-compatible API). Set the provider and key in Settings → Plugins → AI helpers. They are on by default; turn them off with \`multiplex ai off\`. Choose which tasks use them with \`multiplex settings ai-services set\`.`,
        commands: {
          status: cliCommand({
            summary:
              "Show whether the AI helpers are on and ready, and which provider they use",
            options: { json: JSON_OPTION },
            async run(input) {
              const view = await overview();
              if (input.options.json) {
                return { exitCode: 0, stdout: JSON.stringify(view) };
              }
              const ready = view.status.ready
                ? "Ready"
                : `Not ready: ${view.status.message}`;
              return {
                exitCode: 0,
                stdout: [describeProvider(view), ready].join("\n"),
              };
            },
          }),
          on: cliCommand({
            summary:
              "Turn the AI helpers on for thread titles, commit messages, and voice input",
            options: { json: JSON_OPTION },
            async run(input) {
              const view = await setEnabled(true);
              if (input.options.json) {
                return { exitCode: 0, stdout: JSON.stringify(view) };
              }
              return {
                exitCode: 0,
                stdout: view.status.ready
                  ? "AI helpers are on and ready for thread titles, commit messages, and voice input."
                  : `AI helpers are on but not ready: ${view.status.message}`,
              };
            },
          }),
          off: cliCommand({
            summary: "Turn the AI helpers off; nothing is sent to any provider",
            options: { json: JSON_OPTION },
            async run(input) {
              const view = await setEnabled(false);
              return {
                exitCode: 0,
                stdout: input.options.json
                  ? JSON.stringify(view)
                  : "AI helpers are off. Nothing is sent to an AI provider. Run `multiplex ai on` to turn them back on.",
              };
            },
          }),
          usage: cliCommand({
            summary: "Where to see AI spend (billed by your provider)",
            options: { json: JSON_OPTION },
            async run() {
              const view = await overview();
              throw new PluginCliError(
                "Usage is billed to your own provider account; there are no hosted credits.",
                {
                  code: "billed_by_provider",
                  hint:
                    view.provider.state === "configured"
                      ? `Check your ${providerLabel(view.provider.provider)} account dashboard.`
                      : view.status.ready
                        ? "Check your provider's dashboard."
                        : view.status.message,
                },
              );
            },
          }),
        },
      }),
    );
  };
}

export default createBbAiPlugin();
