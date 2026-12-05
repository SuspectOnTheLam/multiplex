import { useEffect, useRef, useState } from "react";

export interface PolledState<T> {
  data: T | null;
  error: string | null;
  loading: boolean;
  refresh(): void;
}

export function usePolling<T>(
  key: string | null,
  load: (signal: AbortSignal) => Promise<T>,
  intervalMs: number | null,
): PolledState<T> {
  const [state, setState] = useState<{
    key: string | null;
    data: T | null;
    error: string | null;
    loading: boolean;
  }>({ key, data: null, error: null, loading: key !== null });
  const [tick, setTick] = useState(0);
  const loadRef = useRef(load);
  useEffect(() => {
    loadRef.current = load;
  });

  useEffect(() => {
    if (key === null) return;
    const controller = new AbortController();
    const schedule: { timer: ReturnType<typeof setTimeout> | null } = {
      timer: null,
    };
    const run = async () => {
      try {
        const data = await loadRef.current(controller.signal);
        if (controller.signal.aborted) return;
        setState({ key, data, error: null, loading: false });
      } catch (error) {
        if (controller.signal.aborted) return;
        setState((current) => ({
          key,
          data: current.key === key ? current.data : null,
          error: error instanceof Error ? error.message : String(error),
          loading: false,
        }));
      }
      if (!controller.signal.aborted && intervalMs !== null) {
        schedule.timer = setTimeout(() => void run(), intervalMs);
      }
    };
    void run();
    return () => {
      controller.abort();
      if (schedule.timer !== null) clearTimeout(schedule.timer);
    };
  }, [intervalMs, key, tick]);

  const current = state.key === key;
  return {
    data: current ? state.data : null,
    error: current ? state.error : null,
    loading: key !== null && (!current || state.loading),
    refresh: () => setTick((value) => value + 1),
  };
}
