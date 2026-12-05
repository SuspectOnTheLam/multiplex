/**
 * WorkspaceContainer: the Durable Object that owns one cloud workspace's container
 * (image: cloud/container/Dockerfile, running mx-agent in "cloud" mode). It uses the raw
 * `ctx.container` API; when containers are unavailable (tests, `wrangler dev` without Docker)
 * `ctx.container` is undefined and launch() fails with CONTAINERS_UNAVAILABLE.
 */
import { DurableObject } from "cloudflare:workers";
import type { Env } from "../env";

export class WorkspaceContainer extends DurableObject<Env> {
  private get container(): Container {
    const c = this.ctx.container;
    if (!c) throw new Error("CONTAINERS_UNAVAILABLE: this Durable Object has no container attached");
    return c;
  }

  /**
   * Starts the container (idempotent) with the given environment. When it exits, the exit is
   * recorded and reported to the owning Workspace DO (`containerExited`), which decides what a
   * dead container means for the workspace (a stale generation is ignored there).
   */
  async launch(env: Record<string, string>, owner?: { workspaceId: string; generation: number }): Promise<{ running: boolean }> {
    const c = this.container;
    if (!c.running) {
      c.start({ env, enableInternet: true });
      const report = async (error: string | null): Promise<void> => {
        await this.ctx.storage.put("lastExit", { at: Date.now(), error });
        if (!owner) return;
        try {
          await this.env.WORKSPACE.get(this.env.WORKSPACE.idFromName(owner.workspaceId)).containerExited(owner.generation, error);
        } catch (e) {
          console.warn("container exit report failed", e);
        }
      };
      this.ctx.waitUntil(
        c.monitor().then(
          () => report(null),
          (e: unknown) => report(e instanceof Error ? e.message : String(e)),
        ),
      );
    }
    return { running: c.running };
  }

  async stop(): Promise<void> {
    const c = this.ctx.container;
    if (c?.running) await c.destroy();
  }

  async status(): Promise<{ available: boolean; running: boolean; lastExit: unknown }> {
    const c = this.ctx.container;
    return { available: !!c, running: !!c?.running, lastExit: (await this.ctx.storage.get("lastExit")) ?? null };
  }
}
