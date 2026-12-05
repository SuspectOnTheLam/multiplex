# AI helpers (your API key)

Multiplex replaces bb's hosted "bb cloud" credits with bring-your-own-key AI.
The plugin id (`bb-ai`), the AI service id (`bb`), and the RPC names
(`overview`, `setEnabled`) are unchanged from bb so settings, selections and
callers keep working.

The plugin registers the `bb` AI service. It writes thread titles and commit
messages (`complete`) and transcribes voice input (`transcribe`) by calling the
provider the user configured, directly from the server, with the user's own key.
Nothing goes through a hosted gateway, and there are no credits or daily limits.

- Settings (Settings → Plugins → AI helpers): `provider` (`openai` default,
  `anthropic`, `openrouter`, `openai-compatible`), `apiKey` (secret), `model`
  (empty = the provider's default small model), `baseUrl` (only for
  `openai-compatible`, e.g. an Ollama or LM Studio `/v1` root).
- With no key in settings the plugin uses the server's `OPENAI_API_KEY`,
  `ANTHROPIC_API_KEY` or `OPENROUTER_API_KEY` for the chosen provider.
  An `openai-compatible` endpoint needs a base URL and model, and no key.
- `status()` is not ready, with a setup hint, until a key (or compatible
  endpoint) is configured, so Automatic skips it and moves on to other services
  such as Codex.
- Voice input uses OpenAI's `/audio/transcriptions` (`gpt-4o-mini-transcribe`);
  other providers refuse voice before sending anything.
- On by default; the choice is stored in kv under `enabled`. `bb ai off` (or the
  `setEnabled` RPC from a client) keeps it off across reloads; another plugin's
  `setEnabled` is refused.
- `bb ai status|on|off [--json]`; `bb ai usage` explains that spend is billed by
  the provider.

What leaves the machine while on: the text of a thread's first prompt (titles),
the changed files with a diff excerpt (commit messages), and voice recordings
with the vocabulary hint (voice input), sent only to the configured provider.
