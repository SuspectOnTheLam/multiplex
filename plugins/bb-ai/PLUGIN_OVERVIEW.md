Thread titles, commit messages, and voice input with your own AI provider key.

## What you get

- An AI service for thread titles (branch names follow the title), commit messages, and voice input, using your OpenAI, Anthropic, OpenRouter, or OpenAI-compatible key.
- No hosted credits and no daily limit: requests go straight from your computer to your provider and are billed to your account there.
- Automatic tries this service first, then other compatible registered services (such as Codex) by plugin id and service id. Without a key it reports a setup hint and Automatic moves on.

## How it works

Pick a provider and paste your API key in this plugin's settings, or set `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, or `OPENROUTER_API_KEY` for the server. For a local model, choose OpenAI-compatible and set the base URL and model. Voice input needs an OpenAI key. Turn the helpers off with `bb ai off`.

## For agents

`bb ai status` reports the provider and readiness. `bb ai off` turns the helpers off and `bb ai on` turns them back on; turn them on only when the user asks. `bb settings ai-services set <task> bb` picks this service for a task, and `bb voice transcribe <file>` tests voice input.

## Requirements

An API key for a supported provider, or an OpenAI-compatible endpoint.
