import { setTimeout as sleep } from "node:timers/promises";
import { serverHealthUrl } from "@bb/host-daemon-contract";
import { z } from "zod";

export const SERVER_LAUNCH_ID_ENV = "MX_HOST_DAEMON_SERVER_LAUNCH_ID";

const DEFAULT_POLL_INTERVAL_MS = 20;
const DEFAULT_REQUEST_TIMEOUT_MS = 1_000;
const DEFAULT_WAIT_TIMEOUT_MS = 60_000;

const launchHealthSchema = z
  .object({
    ok: z.literal(true),
    launchId: z.string().min(1),
  })
  .passthrough();

export interface WaitForServerLaunchArgs {
  serverUrl: string;
  launchId: string;
  fetchImpl?: (url: string, init: RequestInit) => Promise<Response>;
  pollIntervalMs?: number;
  timeoutMs?: number;
  now?: () => number;
}

export type WaitForServerLaunchResult = "ready" | "timed-out";

export function takeServerLaunchIdFromEnv(
  env: NodeJS.ProcessEnv,
): string | null {
  const value = env[SERVER_LAUNCH_ID_ENV]?.trim();
  delete env[SERVER_LAUNCH_ID_ENV];
  return value === undefined || value.length === 0 ? null : value;
}

async function readLaunchId(response: Response): Promise<string | null> {
  try {
    const parsed = launchHealthSchema.safeParse(await response.json());
    return parsed.success ? parsed.data.launchId : null;
  } catch {
    return null;
  }
}

export async function waitForServerLaunch(
  args: WaitForServerLaunchArgs,
): Promise<WaitForServerLaunchResult> {
  const fetchImpl = args.fetchImpl ?? fetch;
  const now = args.now ?? Date.now;
  const deadline = now() + (args.timeoutMs ?? DEFAULT_WAIT_TIMEOUT_MS);
  const url = serverHealthUrl(args.serverUrl);
  while (now() <= deadline) {
    try {
      const response = await fetchImpl(url, {
        signal: AbortSignal.timeout(DEFAULT_REQUEST_TIMEOUT_MS),
      });
      if (!response.ok) {
        await response.body?.cancel();
      } else if ((await readLaunchId(response)) === args.launchId) {
        return "ready";
      }
    } catch {}
    await sleep(args.pollIntervalMs ?? DEFAULT_POLL_INTERVAL_MS);
  }
  return "timed-out";
}
