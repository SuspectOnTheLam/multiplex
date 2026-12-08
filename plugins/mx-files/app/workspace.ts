import { useEffect, useRef, useState } from "react";
import {
  experimental_useEnvironment as useEnvironment,
  useRealtime,
  useRpc,
} from "@get-bb/plugin-sdk/app";
import {
  FILES_CHANGED_CHANNEL,
  filesChangedPayloadSchema,
  type filesRpcContract,
} from "../contract.js";

export type WorkspaceState =
  | { status: "loading" }
  | { status: "missing" }
  | { status: "archived" }
  | { status: "ready"; hostId: string; root: string };

export function useWorkspace(environmentId: string): WorkspaceState {
  const state = useEnvironment(environmentId);
  if (state.status === "loading") return { status: "loading" };
  if (state.status !== "ready") return { status: "missing" };
  const environment = state.environment;
  if (environment.lifecycle.phase !== "active") return { status: "archived" };
  if (environment.path === null || environment.path.length === 0) {
    return { status: "loading" };
  }
  return {
    status: "ready",
    hostId: environment.hostId,
    root: environment.path,
  };
}

export const WATCH_RENEW_MS = 60_000;
export const FALLBACK_POLL_MS = 15_000;
const CHANGE_DEBOUNCE_MS = 250;

export function useFilesVersion(
  environmentId: string,
  workspace: WorkspaceState,
): number {
  const rpc = useRpc<typeof filesRpcContract>();
  const rpcRef = useRef(rpc);
  useEffect(() => {
    rpcRef.current = rpc;
  });
  const [version, setVersion] = useState(0);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const hostId = workspace.status === "ready" ? workspace.hostId : null;
  const root = workspace.status === "ready" ? workspace.root : null;

  const bump = () => {
    if (timer.current !== null) return;
    timer.current = setTimeout(() => {
      timer.current = null;
      setVersion((value) => value + 1);
    }, CHANGE_DEBOUNCE_MS);
  };

  useRealtime(FILES_CHANGED_CHANNEL, (payload) => {
    const parsed = filesChangedPayloadSchema.safeParse(payload);
    if (!parsed.success) return;
    if (parsed.data.hostId === hostId && parsed.data.root === root) bump();
  });

  useEffect(() => {
    if (root === null) return;
    const loop: {
      cancelled: boolean;
      first: boolean;
      timer: ReturnType<typeof setTimeout> | null;
    } = { cancelled: false, first: true, timer: null };
    const watch = async () => {
      const watching = await rpcRef.current
        .call("watch", { environmentId })
        .then((result) => result.watching)
        .catch(() => false);
      if (loop.cancelled) return;
      if (!watching && !loop.first) setVersion((value) => value + 1);
      loop.first = false;
      loop.timer = setTimeout(
        () => void watch(),
        watching ? WATCH_RENEW_MS : FALLBACK_POLL_MS,
      );
    };
    loop.timer = setTimeout(() => void watch(), 0);
    return () => {
      loop.cancelled = true;
      if (loop.timer !== null) clearTimeout(loop.timer);
    };
  }, [environmentId, root]);

  useEffect(
    () => () => {
      if (timer.current !== null) clearTimeout(timer.current);
    },
    [],
  );

  return version;
}

export function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
