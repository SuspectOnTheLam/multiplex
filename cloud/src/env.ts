import type { UserHub } from "./do/user-hub";
import type { RelayHost } from "./do/relay-host";
import type { Workspace } from "./do/workspace";
import type { Session } from "./do/session";
import type { WorkspaceContainer } from "./do/container";
import type { OrgHub } from "./do/org-hub";

/** Bindings, vars and secrets of the multiplex-api Worker (see wrangler.jsonc). */
export interface Env {
  DB: D1Database;
  BLOBS: R2Bucket;
  JOBS: Queue<Job>;

  USER_HUB: DurableObjectNamespace<UserHub>;
  RELAY_HOST: DurableObjectNamespace<RelayHost>;
  WORKSPACE: DurableObjectNamespace<Workspace>;
  SESSION: DurableObjectNamespace<Session>;
  WORKSPACE_CONTAINER: DurableObjectNamespace<WorkspaceContainer>;
  /** M4: one per team org (presence, `team` fan-out). */
  ORG_HUB: DurableObjectNamespace<OrgHub>;

  /** Anonymous telemetry (Workers Analytics Engine dataset `multiplex_telemetry`). */
  TELEMETRY?: AnalyticsEngineDataset;
  /** Telemetry batches per install id (Workers Rate Limiting); absent locally, then a per-isolate limit applies. */
  TELEMETRY_RATE_LIMITER?: RateLimit;

  PUBLIC_ORIGIN: string;
  APP_CALLBACK_URL: string;
  CLOUD_WORKSPACES?: string;
  CLOUD_CONTAINERS?: string;

  GITHUB_CLIENT_ID: string;
  GITHUB_CLIENT_SECRET: string;
  /** Ed25519 private key as a JWK (kty OKP, crv Ed25519, d, x; kid optional). */
  JWT_PRIVATE_JWK: string;
  /** Optional JSON array of retired Ed25519 public JWKs that are still accepted and published. */
  JWT_PREVIOUS_PUBLIC_JWKS?: string;
}

/** Messages on the multiplex-jobs queue. M1 defines no producers yet; the consumer acks unknown jobs. */
export type Job = { type: string; [k: string]: unknown };

export const flagOn = (v: string | undefined): boolean => v === "on";
