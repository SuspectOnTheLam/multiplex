import { z } from "zod";

const entrySchema = z.looseObject({
  type: z.string(),
  key: z.string(),
  text: z.string(),
  startedAt: z.number().optional(),
  status: z.string().optional(),
  metadata: z.record(z.string(), z.unknown()).optional(),
});

const provisioningDataSchema = z.looseObject({
  provisioningId: z.string(),
  status: z.string(),
  entries: z.array(entrySchema),
});

export interface ProvisioningEventLike {
  type: string;
  createdAt: number;
  data: unknown;
}

export type SetupStatus =
  | "pending"
  | "running"
  | "finished"
  | "failed"
  | "cancelled"
  | "not-run";

export interface SetupState {
  status: SetupStatus;
  title: string | null;
  lines: readonly string[];
  durationMs: number | null;
}

const SETUP_KEY_PREFIX = "setup-";
const OUTPUT_KEY = /^setup-output-(\d+)$/;
export const SETUP_OUTPUT_LINE_LIMIT = 400;

export const NO_SETUP: SetupState = {
  status: "not-run",
  title: null,
  lines: [],
  durationMs: null,
};

export function foldSetupState(
  events: readonly ProvisioningEventLike[],
): SetupState {
  const parsed = events
    .filter((event) => event.type === "system/thread-provisioning")
    .map((event) => ({
      createdAt: event.createdAt,
      data: provisioningDataSchema.safeParse(event.data),
    }))
    .flatMap((event) =>
      event.data.success
        ? [{ createdAt: event.createdAt, data: event.data.data }]
        : [],
    );
  const latest = parsed.at(-1);
  if (latest === undefined) return NO_SETUP;
  const attempt = parsed.filter(
    (event) => event.data.provisioningId === latest.data.provisioningId,
  );
  const entries = new Map<string, z.infer<typeof entrySchema>>();
  for (const event of attempt) {
    for (const entry of event.data.entries) {
      if (!entry.key.startsWith(SETUP_KEY_PREFIX)) continue;
      entries.set(entry.key, entry);
    }
  }
  const provisioningStatus = latest.data.status;
  const started = entries.get("setup-started");
  const finished =
    entries.get("setup-completed") ??
    entries.get("setup-failed") ??
    entries.get("setup-cancelled");
  const lines = [...entries.entries()]
    .flatMap(([key, entry]) => {
      const match = OUTPUT_KEY.exec(key);
      return match === null ? [] : [{ index: Number(match[1]), entry }];
    })
    .sort((left, right) => left.index - right.index)
    .map(({ entry }) => entry.text)
    .slice(-SETUP_OUTPUT_LINE_LIMIT);
  const status: SetupStatus = entries.has("setup-failed")
    ? "failed"
    : entries.has("setup-cancelled")
      ? "cancelled"
      : entries.has("setup-completed")
        ? "finished"
        : started !== undefined
          ? provisioningStatus === "active"
            ? "running"
            : provisioningStatus === "cancelled"
              ? "cancelled"
              : "failed"
          : provisioningStatus === "active"
            ? "pending"
            : "not-run";
  const reported = finished?.metadata?.durationMs;
  const durationMs =
    typeof reported === "number" && Number.isFinite(reported)
      ? Math.max(0, reported)
      : started?.startedAt !== undefined &&
          finished?.startedAt !== undefined &&
          finished.startedAt > started.startedAt
        ? finished.startedAt - started.startedAt
        : null;
  return {
    status,
    title: finished?.text ?? started?.text ?? null,
    lines,
    durationMs,
  };
}

export function formatDuration(durationMs: number): string {
  if (durationMs < 1000) return `${durationMs}ms`;
  const seconds = durationMs / 1000;
  if (seconds < 60) return `${Number(seconds.toFixed(1))}s`;
  const minutes = Math.floor(seconds / 60);
  const rest = Math.round(seconds - minutes * 60);
  return rest === 0 ? `${minutes}m` : `${minutes}m ${rest}s`;
}

export const SETUP_STATUS_LABELS: Record<SetupStatus, string> = {
  pending: "Waiting to set up",
  running: "Setting up",
  finished: "Set up",
  failed: "Setup failed",
  cancelled: "Setup cancelled",
  "not-run": "No setup ran",
};
