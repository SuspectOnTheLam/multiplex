/**
 * Desktop update feed under `/api/desktop/v1`, in the shape bb's desktop app reads from its
 * GitHub release feed (`…/releases/download/<tag>/<file>`):
 *
 *   GET /api/desktop/v1/releases/download/desktop-latest/desktop-version.json         (macOS)
 *   GET /api/desktop/v1/releases/download/desktop-latest/desktop-version-linux.json
 *   GET /api/desktop/v1/releases/download/desktop-latest/desktop-version-windows.json
 *   GET /api/desktop/v1/releases/download/desktop-latest/latest-mac.yml               (electron-updater)
 *   GET /api/desktop/v1/releases/download/desktop-latest/<artifact>                    (zip, dmg, …)
 *
 * `desktop-nightly` works the same with `nightly-*.yml`. A file published to R2 at
 * `desktop/releases/<tag>/<file>` is served as is. Until a release is published, the version
 * feeds answer a valid "no update" document (version 0.0.0, which is older than every build), so
 * the app's update check reports "up to date" instead of an error; artifacts answer 404.
 */
import type { AppContext } from "../app";
import { notFound } from "../lib/errors";

const CHANNEL_BY_TAG = { "desktop-latest": "latest", "desktop-nightly": "nightly" } as const;
type Tag = keyof typeof CHANNEL_BY_TAG;
type Channel = (typeof CHANNEL_BY_TAG)[Tag];
type Platform = "macos" | "linux" | "windows";

/** bb's JSON version feed names (packages/desktop-contract version-feed.ts). */
const JSON_FEEDS: Record<string, Platform> = {
  "desktop-version.json": "macos",
  "desktop-version-linux.json": "linux",
  "desktop-version-windows.json": "windows",
};

const NO_RELEASE_VERSION = "0.0.0";
const NO_RELEASE_DATE = "1970-01-01T00:00:00.000Z";
const NO_RELEASE_FILE = "no-release-yet";
/** sha512 of the empty string, base64 (a well-formed placeholder; nothing is ever downloaded). */
const EMPTY_SHA512 = "z4PhNX7vuL3xVChQ1m2AB9Yg5AULVxXcg/SpIdNs6c5H0NE8XYXysP+DGNKHfuwvY7kxvUdBeoGlODJ6+SfaPg==";

const FEED_HEADERS = { "Cache-Control": "public, max-age=300", "Access-Control-Allow-Origin": "*" };

export function desktopR2Key(tag: string, file: string): string {
  return `desktop/releases/${tag}/${file}`;
}

/** The electron-updater channel file for `channel`, or null when `file` is not one. */
function ymlChannel(file: string): Channel | null {
  const m = /^(latest|nightly)(?:-(?:mac|linux|linux-arm64))?\.yml$/.exec(file);
  return m ? (m[1] as Channel) : null;
}

export function noUpdateVersionFeed(channel: Channel, platform: Platform) {
  return {
    schemaVersion: 1 as const,
    channel,
    platform,
    version: NO_RELEASE_VERSION,
    releaseDate: NO_RELEASE_DATE,
    releaseName: "No release yet",
    releaseNotes: null,
    minimumSystemVersion: null,
    files: [{ url: NO_RELEASE_FILE, sha512: EMPTY_SHA512, size: 0 }],
    path: NO_RELEASE_FILE,
    sha512: EMPTY_SHA512,
    stagingPercentage: null,
  };
}

export function noUpdateYml(): string {
  return [
    `version: ${NO_RELEASE_VERSION}`,
    "files:",
    `  - url: ${NO_RELEASE_FILE}`,
    `    sha512: ${EMPTY_SHA512}`,
    "    size: 0",
    `path: ${NO_RELEASE_FILE}`,
    `sha512: ${EMPTY_SHA512}`,
    `releaseDate: '${NO_RELEASE_DATE}'`,
    "",
  ].join("\n");
}

function contentType(file: string): string {
  if (file.endsWith(".json")) return "application/json; charset=utf-8";
  if (file.endsWith(".yml") || file.endsWith(".yaml")) return "text/yaml; charset=utf-8";
  return "application/octet-stream";
}

/** GET /api/desktop/v1/releases/download/:tag/:file */
export async function desktopReleaseFile(c: AppContext): Promise<Response> {
  const tag = c.req.param("tag") ?? "";
  const file = c.req.param("file") ?? "";
  if (!(tag in CHANNEL_BY_TAG) || !/^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/.test(file)) {
    throw notFound("No such release file.");
  }
  const channel = CHANNEL_BY_TAG[tag as Tag];
  const jsonPlatform = JSON_FEEDS[file];
  const yml = ymlChannel(file);
  if (yml !== null && yml !== channel) throw notFound("No such release file.");

  const object = await c.env.BLOBS.get(desktopR2Key(tag, file));
  if (object) {
    const isFeed = jsonPlatform !== undefined || yml !== null;
    return new Response(object.body, {
      status: 200,
      headers: {
        "Content-Type": object.httpMetadata?.contentType ?? contentType(file),
        "Content-Length": String(object.size),
        ETag: object.httpEtag,
        "Cache-Control": isFeed ? FEED_HEADERS["Cache-Control"] : "public, max-age=31536000, immutable",
        "Access-Control-Allow-Origin": "*",
      },
    });
  }
  if (jsonPlatform !== undefined) {
    return new Response(JSON.stringify(noUpdateVersionFeed(channel, jsonPlatform)), {
      status: 200,
      headers: { ...FEED_HEADERS, "Content-Type": contentType(file) },
    });
  }
  if (yml !== null) {
    return new Response(noUpdateYml(), { status: 200, headers: { ...FEED_HEADERS, "Content-Type": contentType(file) } });
  }
  throw notFound("No release has been published yet.");
}
