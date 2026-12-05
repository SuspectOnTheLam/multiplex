import { useSyncExternalStore } from "react";

type Listener = () => void;

let requests = 1;
const listeners = new Set<Listener>();

export function requestNewChatFocus(): void {
  requests += 1;
  for (const listener of listeners) listener();
}

function subscribe(listener: Listener): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function snapshot(): number {
  return requests;
}

export function useNewChatFocusRequest(): number {
  return useSyncExternalStore(subscribe, snapshot, snapshot);
}
