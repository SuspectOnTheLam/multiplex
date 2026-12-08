import type { BbPluginApi } from "@get-bb/plugin-sdk";
import { z } from "zod";
import {
  pullRequestLinkSchema,
  pullRequestSchema,
  type PullRequest,
  type PullRequestLink,
} from "./contract.js";

const PERSISTENCE_ENABLED = true;
const PERSISTENCE_VERSION = 1;

const snapshotRow = z.object({
  url: z.string().url(),
  content: z
    .string()
    .transform((value, ctx): unknown => {
      try {
        return JSON.parse(value);
      } catch {
        ctx.addIssue({ code: "custom", message: "Invalid snapshot JSON" });
        return z.NEVER;
      }
    })
    .pipe(pullRequestSchema),
  fetched_at: z.number(),
});
const overrideRow = z.object({
  environment_id: z.string(),
  link: z
    .string()
    .transform((value, ctx): unknown => {
      try {
        return JSON.parse(value);
      } catch {
        ctx.addIssue({ code: "custom", message: "Invalid link JSON" });
        return z.NEVER;
      }
    })
    .pipe(pullRequestLinkSchema),
});
const linkRow = z.object({
  environment_id: z.string(),
  url: z.string().url().nullable(),
  branch: z.string().nullable(),
  discovered_at: z.number(),
});

export function createPullRequestPersistence(storage: BbPluginApi["storage"]) {
  if (!PERSISTENCE_ENABLED)
    return {
      snapshots: () => [],
      links: () => [],
      overrides: (): { environmentId: string; link: PullRequestLink }[] => [],
      saveSnapshot() {},
      link() {},
      setOverride() {},
      removeEnvironment() {},
    };
  const db = storage.database();
  storage.migrate(db, [
    `CREATE TABLE snapshots (
      url TEXT PRIMARY KEY,
      content TEXT NOT NULL,
      fetched_at INTEGER NOT NULL
    );
    CREATE TABLE links (
      environment_id TEXT PRIMARY KEY,
      url TEXT,
      branch TEXT,
      discovered_at INTEGER NOT NULL
    );
    CREATE INDEX links_url ON links(url);`,
    `CREATE TABLE overrides (
      environment_id TEXT PRIMARY KEY,
      link TEXT NOT NULL,
      set_at INTEGER NOT NULL
    );`,
  ]);
  if (db.pragma("user_version", { simple: true }) !== PERSISTENCE_VERSION)
    db.transaction(() => {
      db.exec("DELETE FROM links; DELETE FROM snapshots;");
      db.pragma(`user_version = ${PERSISTENCE_VERSION}`);
    })();
  const prune = () =>
    db
      .prepare(
        "DELETE FROM snapshots WHERE NOT EXISTS (SELECT 1 FROM links WHERE links.url = snapshots.url)",
      )
      .run();
  function readRows<T>(
    table: "snapshots" | "links" | "overrides",
    schema: z.ZodType<T>,
  ) {
    const valid: T[] = [];
    for (const raw of db
      .prepare(`SELECT rowid AS row_id, * FROM ${table}`)
      .all()) {
      const result = schema.safeParse(raw);
      if (result.success) {
        valid.push(result.data);
        continue;
      }
      const identity = z.object({ row_id: z.number() }).safeParse(raw);
      if (!identity.success) continue;
      db.transaction(() => {
        if (table === "snapshots")
          db.prepare(
            "DELETE FROM links WHERE url = (SELECT url FROM snapshots WHERE rowid = ?)",
          ).run(identity.data.row_id);
        db.prepare(`DELETE FROM ${table} WHERE rowid = ?`).run(
          identity.data.row_id,
        );
      })();
    }
    return valid;
  }
  prune();
  return {
    snapshots() {
      return readRows("snapshots", snapshotRow).map((row) => ({
        pullRequest: row.content,
        fetchedAt: row.fetched_at,
      }));
    },
    links() {
      const links = readRows("links", linkRow).map((row) => ({
        environmentId: row.environment_id,
        url: row.url,
        branch: row.branch,
        discoveredAt: row.discovered_at,
      }));
      prune();
      return links;
    },
    overrides(): { environmentId: string; link: PullRequestLink }[] {
      return readRows("overrides", overrideRow).map((row) => ({
        environmentId: row.environment_id,
        link: row.link,
      }));
    },
    setOverride(environmentId: string, link: PullRequestLink) {
      if (link.kind === "automatic") {
        db.prepare("DELETE FROM overrides WHERE environment_id = ?").run(
          environmentId,
        );
        return;
      }
      db.prepare(
        `INSERT INTO overrides (environment_id, link, set_at) VALUES (?, ?, ?)
        ON CONFLICT(environment_id) DO UPDATE SET link = excluded.link, set_at = excluded.set_at`,
      ).run(environmentId, JSON.stringify(link), Date.now());
    },
    saveSnapshot(pullRequest: PullRequest, fetchedAt: number) {
      db.prepare(
        `INSERT INTO snapshots (url, content, fetched_at) VALUES (?, ?, ?)
        ON CONFLICT(url) DO UPDATE SET content = excluded.content, fetched_at = excluded.fetched_at
        WHERE snapshots.content != excluded.content`,
      ).run(pullRequest.url, JSON.stringify(pullRequest), fetchedAt);
    },
    link(
      environmentId: string,
      url: string | null,
      branch: string | null,
      discoveredAt: number,
    ) {
      db.transaction(() => {
        const { changes } = db
          .prepare(
            `INSERT INTO links (environment_id, url, branch, discovered_at) VALUES (?, ?, ?, ?)
          ON CONFLICT(environment_id) DO UPDATE SET url = excluded.url, branch = excluded.branch,
          discovered_at = excluded.discovered_at
          WHERE links.url IS NOT excluded.url OR links.branch IS NOT excluded.branch`,
          )
          .run(environmentId, url, branch, discoveredAt);
        if (changes > 0) prune();
      })();
    },
    removeEnvironment(environmentId: string) {
      db.transaction(() => {
        db.prepare("DELETE FROM links WHERE environment_id = ?").run(
          environmentId,
        );
        db.prepare("DELETE FROM overrides WHERE environment_id = ?").run(
          environmentId,
        );
        prune();
      })();
    },
  };
}
export type PullRequestPersistence = ReturnType<
  typeof createPullRequestPersistence
>;
