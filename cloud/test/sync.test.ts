import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { applyPush, pullChanges, type Change } from "../src/routes/sync";
import { api, authed, mockGitHub, newGitHubUser, postJson, signIn, type GitHubMock } from "./helpers";
import type { TokenResponse } from "../src/routes/auth";

let gh: GitHubMock;
let me: TokenResponse;
beforeEach(async () => {
  gh = mockGitHub();
  me = await signIn(gh);
});
afterEach(() => vi.restoreAllMocks());

const push = (changes: unknown[], token = me.accessToken, deviceId = "mac-1") =>
  postJson("/v1/sync/push", { deviceId, changes }, token);
const pull = async (after: number, limit?: number, token = me.accessToken) => {
  const q = new URLSearchParams({ after: String(after), ...(limit ? { limit: String(limit) } : {}) });
  const res = await api(`/v1/sync/pull?${q}`, authed(token));
  expect(res.status).toBe(200);
  const page = await res.json<any>();
  // M3: every change names the device session that pushed it (exact values: m3.test.ts).
  // Changes written without a device (applyPush called directly) have none.
  for (const c of page.changes) {
    if ("deviceId" in c) expect(typeof c.deviceId).toBe("string");
    delete c.deviceId;
  }
  return page;
};

describe("sync push/pull", () => {
  it("accepts new entities and pulls them back with a revision cursor", async () => {
    const res = await push([
      { entity: "repo", id: "r1", revision: 1, data: { name: "multiplex" } },
      { entity: "workspace", id: "w1", revision: 3, data: { title: "Fix bug", branch: "fix-bug", stats: { files: 1, additions: 2, deletions: 0 } } },
    ]);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ accepted: 2, revision: 1, conflicts: [] });

    const page = await pull(0);
    expect(page.hasMore).toBe(false);
    expect(page.revision).toBe(1);
    expect(page.changes).toEqual([
      { entity: "repo", id: "r1", revision: 1, data: { name: "multiplex" }, serverRevision: 1 },
      {
        entity: "workspace",
        id: "w1",
        revision: 3,
        data: { title: "Fix bug", branch: "fix-bug", stats: { files: 1, additions: 2, deletions: 0 } },
        serverRevision: 1,
      },
    ]);
    expect(await pull(1)).toEqual({ changes: [], revision: 1, hasMore: false });
  });

  it("newest revision wins; stale and equal revisions are conflicts", async () => {
    await push([{ entity: "workspace", id: "w1", revision: 5, data: { title: "v5" } }]);
    const stale = await (await push([{ entity: "workspace", id: "w1", revision: 4, data: { title: "v4" } }])).json<any>();
    expect(stale).toEqual({ accepted: 0, revision: 1, conflicts: [{ entity: "workspace", id: "w1", revision: 5 }] });
    const equal = await (await push([{ entity: "workspace", id: "w1", revision: 5, data: { title: "other" } }])).json<any>();
    expect(equal.accepted).toBe(0);
    const newer = await (await push([{ entity: "workspace", id: "w1", revision: 6, data: { title: "v6" } }])).json<any>();
    expect(newer).toEqual({ accepted: 1, revision: 2, conflicts: [] });
    const page = await pull(0);
    expect(page.changes).toEqual([{ entity: "workspace", id: "w1", revision: 6, data: { title: "v6" }, serverRevision: 2 }]);
  });

  it("collapses duplicates in one push and mixes accepted and rejected changes", async () => {
    await push([{ entity: "session", id: "s1", revision: 10, data: { status: "idle" } }]);
    const res = await (
      await push([
        { entity: "repo", id: "r1", revision: 1, data: { name: "a" } },
        { entity: "repo", id: "r1", revision: 2, data: { name: "b" } },
        { entity: "session", id: "s1", revision: 9, data: { status: "working" } },
      ])
    ).json<any>();
    expect(res.accepted).toBe(1);
    expect(res.conflicts).toEqual([{ entity: "session", id: "s1", revision: 10 }]);
    const page = await pull(1);
    expect(page.changes).toEqual([{ entity: "repo", id: "r1", revision: 2, data: { name: "b" }, serverRevision: 2 }]);
  });

  it("syncs deletions as tombstones", async () => {
    await push([{ entity: "workspace", id: "w9", revision: 1, data: { title: "temp" } }]);
    const del = await (await push([{ entity: "workspace", id: "w9", revision: 2, deleted: true }])).json<any>();
    expect(del.accepted).toBe(1);
    const page = await pull(0);
    expect(page.changes).toEqual([{ entity: "workspace", id: "w9", revision: 2, deleted: true, serverRevision: 2 }]);
    // A stale resurrection is rejected.
    expect((await (await push([{ entity: "workspace", id: "w9", revision: 1, data: { title: "back" } }])).json<any>()).accepted).toBe(0);
  });

  it("isolates users", async () => {
    await push([{ entity: "repo", id: "shared-id", revision: 7, data: { name: "mine" } }]);
    const other = await signIn(gh, newGitHubUser());
    const otherPush = await (await push([{ entity: "repo", id: "shared-id", revision: 1, data: { name: "theirs" } }], other.accessToken)).json<any>();
    expect(otherPush).toEqual({ accepted: 1, revision: 1, conflicts: [] });
    expect((await pull(0, undefined, other.accessToken)).changes[0].data).toEqual({ name: "theirs" });
    expect((await pull(0)).changes[0].data).toEqual({ name: "mine" });
  });

  it("paginates without splitting a push", async () => {
    // Push 1: 3 entities (server revision 1); push 2: 3 entities (2); push 3: 1 entity (3).
    const mk = (prefix: string, n: number): Change[] =>
      Array.from({ length: n }, (_, i) => ({ entity: "repo" as const, id: `${prefix}${i}`, revision: 1, data: { i } }));
    await applyPush(env, me.user.id, mk("a", 3));
    await applyPush(env, me.user.id, mk("b", 3));
    await applyPush(env, me.user.id, mk("c", 1));

    const p1 = await pullChanges(env, me.user.id, 0, 2); // boundary lands inside push 1 → whole push returned
    expect(p1.changes.map((c) => c.id)).toEqual(["a0", "a1", "a2"]);
    expect(p1).toMatchObject({ revision: 1, hasMore: true });
    const p2 = await pullChanges(env, me.user.id, p1.revision, 3);
    expect(p2.changes.map((c) => c.id)).toEqual(["b0", "b1", "b2"]);
    expect(p2).toMatchObject({ revision: 2, hasMore: true });
    const p3 = await pullChanges(env, me.user.id, p2.revision, 3);
    expect(p3.changes.map((c) => c.id)).toEqual(["c0"]);
    expect(p3).toMatchObject({ revision: 3, hasMore: false });

    // Same through HTTP.
    const h = await pull(0, 3);
    expect(h.changes).toHaveLength(3);
    expect(h.hasMore).toBe(true);
  });

  it("an entity updated later moves to the later revision only", async () => {
    await applyPush(env, me.user.id, [{ entity: "repo", id: "x", revision: 1, data: { v: 1 } }]);
    await applyPush(env, me.user.id, [{ entity: "repo", id: "y", revision: 1, data: { v: 1 } }]);
    await applyPush(env, me.user.id, [{ entity: "repo", id: "x", revision: 2, data: { v: 2 } }]);
    const all = await pullChanges(env, me.user.id, 0, 100);
    expect(all.changes.map((c) => [c.id, c.serverRevision])).toEqual([
      ["y", 2],
      ["x", 3],
    ]);
  });

  it("validates input strictly", async () => {
    const cases: unknown[] = [
      [{ entity: "user", id: "x", revision: 1, data: {} }],
      [{ entity: "repo", id: "", revision: 1, data: {} }],
      [{ entity: "repo", id: "x", revision: -1, data: {} }],
      [{ entity: "repo", id: "x", revision: 1.5, data: {} }],
      [{ entity: "repo", id: "x", revision: 1 }],
      [{ entity: "repo", id: "x", revision: 1, deleted: true, data: {} }],
      [{ entity: "repo", id: "x", revision: 1, data: { blob: "x".repeat(17 * 1024) } }],
      [{ entity: "repo", id: "x", revision: 1, data: {}, extra: true }],
    ];
    for (const changes of cases) {
      const res = await push(changes as unknown[]);
      expect(res.status, JSON.stringify(changes).slice(0, 80)).toBe(400);
      expect((await res.json<any>()).error.code).toBe("INVALID_REQUEST");
    }
    const tooMany = Array.from({ length: 201 }, (_, i) => ({ entity: "repo", id: `r${i}`, revision: 1, data: {} }));
    expect((await push(tooMany)).status).toBe(400);
    expect((await postJson("/v1/sync/push", { changes: [] }, me.accessToken)).status).toBe(400);
    expect((await api("/v1/sync/pull?after=-1", authed(me.accessToken))).status).toBe(400);
    expect((await api("/v1/sync/pull?limit=5000", authed(me.accessToken))).status).toBe(400);
  });

  it("an empty or fully stale push does not bump the revision", async () => {
    expect(await (await push([])).json()).toEqual({ accepted: 0, revision: 0, conflicts: [] });
  });
});
