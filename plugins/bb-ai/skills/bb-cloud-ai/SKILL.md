---
name: bb-cloud-ai
description: "Check, configure, turn off, or troubleshoot the AI helpers that write thread titles and commit messages and transcribe voice input with the user's own provider API key."
---

# AI helpers (your API key)

The AI helpers are the `bb` AI service from the `bb-ai` plugin. They write thread
titles (branch names follow the title) and commit messages and transcribe voice
input by calling the user's own AI provider with the user's own key. There are no
hosted credits and no daily limit; spend is billed by the provider.

- Configure in Settings → Plugins → AI helpers: provider (`openai`, `anthropic`,
  `openrouter`, `openai-compatible`), API key, optional model, and a base URL for
  OpenAI-compatible endpoints (Ollama, LM Studio, vLLM). With no key in settings,
  the server's `OPENAI_API_KEY`, `ANTHROPIC_API_KEY` or `OPENROUTER_API_KEY` is
  used. Never ask the user to paste a key into chat; point them to the settings.
- Without a key the service reports not ready with a setup hint, and Automatic
  skips it (for example to Codex, which uses the user's Codex login).
- `bb ai status [--json]` shows the provider, model, where the key came from, and
  readiness. `bb ai off [--json]` turns the helpers off; `bb ai on [--json]` turns
  them back on. Only turn them on when the user asks: they send prompt text,
  diffs, and voice recordings to the configured provider.
- Which service handles each task is a core setting:
  `bb settings ai-services set <thread-title|commit-message|voice> bb` picks the
  helpers, `automatic` tries them first and then other compatible services, and
  `off` turns the task off. `bb settings ai-services test thread-title` runs a
  sample.
- Voice input needs an OpenAI key (`gpt-4o-mini-transcribe`). Recordings must be
  WebM, Ogg, MP4/M4A, MP3, WAV, FLAC, or AAC and at most 25 MB; anything else is
  refused before contacting the provider. `bb voice transcribe <file>` tests it.
- A rejected key (HTTP 401/403) or rate limit (429) shows up as the service's
  error; fix the key in settings.
