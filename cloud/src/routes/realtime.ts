/** WebSocket entry points: uplink → UserHub, relay host/connect → RelayHost. */
import { z } from "zod";
import { requireWebSocket, type AppContext } from "../app";
import { forbidden, notFound } from "../lib/errors";
import { clientId, readQuery } from "../lib/validate";

/** Builds the internal request a Durable Object sees: only identity headers chosen by the Worker. */
function internalUpgrade(c: AppContext, path: string, extra: Record<string, string> = {}): Request {
  const auth = c.get("auth");
  const headers = new Headers({
    Upgrade: "websocket",
    "x-mx-user-id": auth.sub,
    "x-mx-session-id": auth.sid,
    // The socket must re-auth before this token expires (src/lib/socket-auth.ts).
    "x-mx-token-exp": String(auth.exp),
    ...extra,
  });
  for (const h of ["sec-websocket-key", "sec-websocket-version", "sec-websocket-protocol", "sec-websocket-extensions"]) {
    const v = c.req.header(h);
    if (v) headers.set(h, v);
  }
  return new Request(`https://internal${path}`, { headers });
}

/** GET /v1/uplink (WebSocket). The upgrade carries `Authorization: Bearer`; the hello frame re-proves it. */
export async function uplink(c: AppContext): Promise<Response> {
  requireWebSocket(c);
  const hub = c.env.USER_HUB.get(c.env.USER_HUB.idFromName(c.get("auth").sub));
  return hub.fetch(internalUpgrade(c, "/uplink"));
}

const HostQuery = z.object({ deviceId: clientId });
const ConnectQuery = z.object({ host: clientId });

/** GET /v1/relay/host?deviceId=… — deviceId must be the caller's own device session id. */
export async function relayHost(c: AppContext): Promise<Response> {
  requireWebSocket(c);
  const { deviceId } = readQuery(c, HostQuery);
  if (deviceId !== c.get("auth").sid) {
    throw forbidden("deviceId must be this device's id (the deviceId returned at sign-in).", "DEVICE_MISMATCH");
  }
  const stub = c.env.RELAY_HOST.get(c.env.RELAY_HOST.idFromName(deviceId));
  return stub.fetch(internalUpgrade(c, "/host", { "x-mx-device-id": deviceId }));
}

/** GET /v1/relay/connect?host=<deviceId> — only to a live host device of the same user. */
export async function relayConnect(c: AppContext): Promise<Response> {
  requireWebSocket(c);
  const { host } = readQuery(c, ConnectQuery);
  const auth = c.get("auth");
  const row = await c.env.DB.prepare("SELECT user_id, revoked_at FROM device_sessions WHERE id = ?")
    .bind(host)
    .first<{ user_id: string; revoked_at: number | null }>();
  // Same answer for "no such device" and "someone else's device": don't leak device ids.
  if (!row || row.user_id !== auth.sub || row.revoked_at !== null) throw notFound("No such host.", "HOST_NOT_FOUND");
  const stub = c.env.RELAY_HOST.get(c.env.RELAY_HOST.idFromName(host));
  return stub.fetch(internalUpgrade(c, "/connect", { "x-mx-device-id": host }));
}
