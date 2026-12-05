/** multiplex-api Worker entry point (docs/protocols.md §4). */
import type { Env, Job } from "./env";
import { buildApp } from "./app";
import { ROUTES } from "./routes";
import { sweepExpired } from "./routes/auth";

export { UserHub } from "./do/user-hub";
export { RelayHost } from "./do/relay-host";
export { Workspace } from "./do/workspace";
export { Session } from "./do/session";
export { WorkspaceContainer } from "./do/container";
// M4 foundation
export { OrgHub } from "./do/org-hub";

/** Built at module load: throws (and fails startup) if any route lacks an access policy. */
export const app = buildApp(ROUTES);

export default {
  fetch: app.fetch,

  async scheduled(_controller, env, ctx) {
    ctx.waitUntil(sweepExpired(env));
  },

  async queue(batch, _env) {
    // M1 defines no job types yet; acknowledge so nothing piles up, and log what arrived.
    for (const msg of batch.messages) {
      console.warn("multiplex-jobs: unhandled job", (msg.body as Job | undefined)?.type ?? "(no type)");
      msg.ack();
    }
  },
} satisfies ExportedHandler<Env, Job>;
