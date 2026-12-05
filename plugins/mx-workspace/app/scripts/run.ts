import { toast } from "sonner";
import type {
  ExperimentalPanelController,
  ExperimentalPluginActionContext,
  PluginBrowserBbSdk,
} from "@get-bb/plugin-sdk/app";
import { WORKSPACE_TAB_REFERENCE } from "../inspector/tab.js";
import {
  BB_SETUP_SCRIPT,
  MULTIPLEX_SETTINGS_FILE,
  mergeSettingsFiles,
  parseSettingsFile,
  SETTINGS_FILES,
  type ResolvedScripts,
  type SettingsFile,
  type WorkspaceScripts,
} from "./settings.js";

export const RUN_TERMINAL_TITLE = "Run";
export const SETUP_TERMINAL_TITLE = "Setup";

type ScriptContext = Pick<ExperimentalPluginActionContext, "sdk" | "navigate">;

type RunContext = ScriptContext & {
  panel?: Pick<ExperimentalPanelController, "openTab">;
};

export interface WorkspaceCheckout {
  environmentId: string;
  hostId: string;
  path: string;
}

function decodeContent(content: string, encoding: "base64" | "utf8"): string {
  if (encoding === "utf8") return content;
  const bytes = Uint8Array.from(atob(content), (char) => char.charCodeAt(0));
  return new TextDecoder().decode(bytes);
}

export function encodeBase64(text: string): string {
  let binary = "";
  for (const byte of new TextEncoder().encode(text)) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

async function readWorkspaceFile(
  sdk: PluginBrowserBbSdk,
  checkout: WorkspaceCheckout,
  file: string,
): Promise<string | null> {
  try {
    const result = await sdk.files.read({
      hostId: checkout.hostId,
      rootPath: checkout.path,
      path: `${checkout.path}/${file}`,
    });
    return decodeContent(result.content, result.contentEncoding);
  } catch {
    return null;
  }
}

export async function readWorkspaceScripts(
  sdk: PluginBrowserBbSdk,
  checkout: WorkspaceCheckout,
): Promise<ResolvedScripts> {
  const files = await Promise.all(
    SETTINGS_FILES.map(
      async (
        file,
      ): Promise<{ file: SettingsFile; scripts: WorkspaceScripts } | null> => {
        const text = await readWorkspaceFile(sdk, checkout, file);
        return text === null
          ? null
          : { file, scripts: parseSettingsFile(file, text) };
      },
    ),
  );
  return mergeSettingsFiles(
    files.filter((entry): entry is NonNullable<typeof entry> => entry !== null),
  );
}

export async function hasBbSetupScript(
  sdk: PluginBrowserBbSdk,
  checkout: WorkspaceCheckout,
): Promise<boolean> {
  return (await readWorkspaceFile(sdk, checkout, BB_SETUP_SCRIPT)) !== null;
}

export function setupCommand(
  scripts: Pick<WorkspaceScripts, "setup">,
  hasBbScript: boolean,
): string | null {
  if (scripts.setup !== null) return scripts.setup;
  return hasBbScript ? `env bash ${BB_SETUP_SCRIPT}` : null;
}

export async function resolveCheckout(
  sdk: PluginBrowserBbSdk,
  threadId: string,
): Promise<WorkspaceCheckout | null> {
  const thread = await sdk.threads.get({ threadId });
  if (thread.environmentId === null) {
    toast.error("This chat has no workspace to run in.");
    return null;
  }
  const environment = await sdk.environments.get({
    environmentId: thread.environmentId,
  });
  if (environment.path === null) {
    toast.error("This workspace has no checkout to run in.");
    return null;
  }
  return {
    environmentId: environment.id,
    hostId: environment.hostId,
    path: environment.path,
  };
}

export async function stopScriptTerminals(
  sdk: PluginBrowserBbSdk,
  title: string,
  environmentId: string,
  threadIds: readonly string[],
): Promise<void> {
  const lists = await Promise.all([
    sdk.terminals.list({
      scope: { kind: "environment", environmentId },
    }),
    ...[...new Set(threadIds)].map((id) =>
      sdk.terminals.list({ scope: { kind: "thread", threadId: id } }),
    ),
  ]);
  const sessions = lists.flatMap((list) => list.sessions);
  await Promise.all(
    sessions
      .filter(
        (session) => session.title === title && session.status === "running",
      )
      .map((session) =>
        sdk.terminals
          .close({ terminalId: session.id, mode: "force" })
          .catch(() => undefined),
      ),
  );
}

export async function openScriptTerminal(
  { sdk, navigate, panel }: RunContext,
  threadId: string,
  title: string,
  command: string,
): Promise<string> {
  const terminal = await sdk.terminals.create({
    scope: { kind: "thread", threadId },
    cols: 120,
    rows: 32,
    title,
    start: { mode: "shell" },
  });
  if (panel === undefined) {
    await navigate.experimental_openTerminal({ terminalId: terminal.id });
  } else {
    panel.openTab({ tab: WORKSPACE_TAB_REFERENCE });
  }
  await sdk.terminals.input({
    terminalId: terminal.id,
    dataBase64: encodeBase64(`${command}\n`),
  });
  return terminal.id;
}

export async function runWorkspaceScript(
  context: RunContext,
  threadId: string,
  workspaceThreadIds: readonly string[] = [threadId],
): Promise<void> {
  const checkout = await resolveCheckout(context.sdk, threadId);
  if (checkout === null) return;
  const scripts = await readWorkspaceScripts(context.sdk, checkout);
  if (scripts.run === null) {
    toast.error(
      `No run script. Add [scripts] run = "…" to ${MULTIPLEX_SETTINGS_FILE}.`,
    );
    return;
  }
  if (scripts.runMode === "nonconcurrent") {
    await stopScriptTerminals(
      context.sdk,
      RUN_TERMINAL_TITLE,
      checkout.environmentId,
      [threadId, ...workspaceThreadIds],
    );
  }
  await openScriptTerminal(context, threadId, RUN_TERMINAL_TITLE, scripts.run);
}

export async function runSetupScript(
  context: ScriptContext,
  threadId: string,
  workspaceThreadIds: readonly string[] = [threadId],
): Promise<void> {
  const checkout = await resolveCheckout(context.sdk, threadId);
  if (checkout === null) return;
  const [scripts, hasBbScript] = await Promise.all([
    readWorkspaceScripts(context.sdk, checkout),
    hasBbSetupScript(context.sdk, checkout),
  ]);
  const command = setupCommand(scripts, hasBbScript);
  if (command === null) {
    toast.error(
      `No setup script. Add ${BB_SETUP_SCRIPT} or [scripts] setup = "…" to ${MULTIPLEX_SETTINGS_FILE}.`,
    );
    return;
  }
  await stopScriptTerminals(
    context.sdk,
    SETUP_TERMINAL_TITLE,
    checkout.environmentId,
    [threadId, ...workspaceThreadIds],
  );
  await openScriptTerminal(
    { sdk: context.sdk, navigate: context.navigate },
    threadId,
    SETUP_TERMINAL_TITLE,
    command,
  );
}
