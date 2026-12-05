import type { ThreadEvent } from "./provider-event.js";
import { BRAND } from "./brand.js";

const BB_THREAD_NAME_PREFIX = `[${BRAND.productName}] `;
const UPSTREAM_THREAD_NAME_PREFIX = `[${BRAND.upstream.productName}] `;

export function toProviderExternalThreadName(title: string): string {
  return `${BB_THREAD_NAME_PREFIX}${title}`;
}

export function fromProviderExternalThreadName(name: string): string {
  for (const prefix of [BB_THREAD_NAME_PREFIX, UPSTREAM_THREAD_NAME_PREFIX]) {
    if (name.startsWith(prefix)) {
      return name.slice(prefix.length);
    }
  }
  return name;
}

export function normalizeProviderThreadNameEvent(
  event: ThreadEvent,
): ThreadEvent {
  if (event.type !== "thread/name/updated") {
    return event;
  }
  return {
    ...event,
    threadName: fromProviderExternalThreadName(event.threadName),
  };
}
