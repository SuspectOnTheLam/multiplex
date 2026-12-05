// Bench server entry for the scripted echo provider. The bridge itself is the
// repository's tests/scripted-echo-provider (copied at run time by lib/echo.ts);
// this file registers it as a provider "scripted-echo" so a real runtime can
// drive it (bb's own suites register it in-process instead). Fake provider
// only: no network, no credentials, no model calls.
import type { BbPluginApi } from "@get-bb/plugin-sdk";

export default function scriptedEchoProvider(bb: BbPluginApi): void {
  bb.providers.register({
    id: "scripted-echo",
    displayName: "Scripted echo (bench)",
    icon: "Zap",
    strings: {
      signInHint: "Offline fake provider.",
      expiredHint: "Never expires.",
      installUrl: "https://example.invalid/",
      brandPrefix: "Echo ",
      planModeCopy: "Echo plan.",
      iconTint: { light: "#b45309", dark: "#fcd34d" },
    },
    maintenance: { health: false, usage: false, installation: false },
    capabilities: {
      supportsServiceTier: false,
      supportsNativeUserQuestion: false,
      fork: "none",
      supportsManualCompaction: false,
      supportsThreadArchive: false,
      supportsThreadRename: false,
      permissionModes: ["accept-edits", "auto", "full"],
      reasoningLevels: ["low", "medium", "high"],
    },
    reasoningLevels: [
      { id: "low", label: "Low" },
      { id: "medium", label: "Medium" },
      { id: "high", label: "High" },
    ],
    serviceTiers: [{ id: "default", label: "Default" }],
    composerActions: [],
    env: { passthrough: [] },
    models: {
      fallback: [
        {
          id: "fake-model",
          displayName: "Fake Model",
          description: "Scripted",
          supportedReasoningEfforts: [
            { reasoningEffort: "low", description: "Low" },
            { reasoningEffort: "medium", description: "Medium" },
            { reasoningEffort: "high", description: "High" },
          ],
          defaultReasoningEffort: "medium",
          isDefault: true,
        } as any,
      ],
    },
  } as any);
}
