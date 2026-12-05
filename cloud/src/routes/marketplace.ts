/**
 * The `multiplex-official` plugin catalog: `GET /marketplace/v2/multiplex-official.json`.
 *
 * Same v2 schema as bb's `bb-community` catalog (getbb.app/marketplace/v2/marketplace.json), so the
 * app's catalog service reads it unchanged. The published document lives in R2 at
 * `marketplace/v2/multiplex-official.json` (upload with
 * `wrangler r2 object put multiplex-blobs/marketplace/v2/multiplex-official.json --file … --remote`);
 * until one is uploaded the Worker serves the repo snapshot `catalog/multiplex-official.json`
 * (an empty plugin list). Either way it answers with an ETag and honors If-None-Match.
 */
import { z } from "zod";
import snapshotJson from "../../catalog/multiplex-official.json";
import type { AppContext } from "../app";
import { sha256Hex } from "../lib/crypto";

export const MULTIPLEX_MARKETPLACE_NAME = "multiplex-official";
export const MULTIPLEX_MARKETPLACE_R2_KEY = `marketplace/v2/${MULTIPLEX_MARKETPLACE_NAME}.json`;

/** The envelope the app requires before it looks at entries (entries are validated by the app). */
export const MarketplaceEnvelope = z.object({
  schemaVersion: z.literal(2),
  name: z.literal(MULTIPLEX_MARKETPLACE_NAME),
  displayName: z.string().min(1),
  description: z.string().min(1).optional(),
  plugins: z.array(z.object({ id: z.string().regex(/^[a-z0-9][a-z0-9-]*$/) }).passthrough()),
});

/** Validated at module load: a bad snapshot fails the first request loudly. */
const SNAPSHOT_BODY = JSON.stringify(MarketplaceEnvelope.parse(snapshotJson));
let snapshotEtag: Promise<string> | undefined;

const HEADERS = {
  "Content-Type": "application/json; charset=utf-8",
  "Cache-Control": "public, max-age=300, stale-while-revalidate=3600",
  "Access-Control-Allow-Origin": "*",
};

function matches(ifNoneMatch: string | undefined, etag: string): boolean {
  return !!ifNoneMatch && ifNoneMatch.split(",").some((t) => t.trim() === etag || t.trim() === `W/${etag}` || t.trim() === "*");
}

/** GET /marketplace/v2/multiplex-official.json */
export async function multiplexMarketplace(c: AppContext): Promise<Response> {
  const object = await c.env.BLOBS.get(MULTIPLEX_MARKETPLACE_R2_KEY);
  let body: string;
  let etag: string;
  if (object) {
    body = await object.text();
    etag = object.httpEtag;
  } else {
    body = SNAPSHOT_BODY;
    snapshotEtag ??= sha256Hex(SNAPSHOT_BODY).then((h) => `"${h.slice(0, 32)}"`);
    etag = await snapshotEtag;
  }
  const headers = { ...HEADERS, ETag: etag };
  if (matches(c.req.header("if-none-match"), etag)) return new Response(null, { status: 304, headers });
  return new Response(body, { status: 200, headers });
}
