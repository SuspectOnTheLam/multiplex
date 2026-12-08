import type {
  ExperimentalSettingsSection,
  ExperimentalSettingsTarget,
} from "@get-bb/plugin-sdk";

const SETTINGS_SECTIONS: Record<ExperimentalSettingsSection, true> = {
  general: true,
  providers: true,
  "ai-services": true,
  appearance: true,
  keyboard: true,
  browser: true,
  files: true,
  projects: true,
  machines: true,
  mobile: true,
  devices: true,
  "environment-variables": true,
  updates: true,
  plugins: true,
  marketplaces: true,
  experiments: true,
  community: true,
  archived: true,
};

export function assertTestSettingsTarget(
  target: ExperimentalSettingsTarget | undefined,
): void {
  if (
    target !== undefined &&
    !Object.hasOwn(SETTINGS_SECTIONS, target.section)
  ) {
    throw new RangeError(
      `Unknown settings section "${String(target.section)}"`,
    );
  }
  const projectId = target?.experimental_projectId;
  if (projectId !== undefined) {
    if (target?.section !== "projects") {
      throw new RangeError(
        `experimental_projectId needs section "projects", got "${String(target?.section)}"`,
      );
    }
    if (typeof projectId !== "string" || projectId.length === 0) {
      throw new RangeError("experimental_projectId must be a project id");
    }
  }
}

export function assertTestMessageSeq(messageSeq: number | undefined): void {
  if (
    messageSeq !== undefined &&
    (!Number.isSafeInteger(messageSeq) || messageSeq < 0)
  ) {
    throw new RangeError(
      `messageSeq must be a non-negative integer, got ${messageSeq}`,
    );
  }
}

export function testThreadHref(
  threadId: string,
  options?: { messageSeq?: number },
): string {
  const messageSeq = options?.messageSeq;
  assertTestMessageSeq(messageSeq);
  const path = `/threads/${threadId}`;
  return messageSeq === undefined ? path : `${path}#msg=${messageSeq}`;
}

export function testSettingsHref(
  target: ExperimentalSettingsTarget | undefined,
  pluginId: string,
): string {
  assertTestSettingsTarget(target);
  if (target === undefined) {
    return `/settings/plugins/${encodeURIComponent(pluginId)}`;
  }
  if (target.experimental_projectId !== undefined) {
    return `/settings/projects/${encodeURIComponent(target.experimental_projectId)}`;
  }
  return target.section === "general"
    ? "/settings"
    : `/settings/${target.section}`;
}
