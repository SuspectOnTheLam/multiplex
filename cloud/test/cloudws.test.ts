/**
 * M4 cloud workspaces (protocols.md §6.4.9, §6.9; owner: cloudws), with containers off:
 * the Session inbox (ordering, claim/ack, steer vs queue, redelivery after reconnect), a fake
 * container that connects back with the workspace secret, claims messages and posts events and
 * items, items read with `after`, sleep/wake/archive and their refusals, idle sleep, and access.
 */
import { runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Workspace } from "../src/do/workspace";
import { fitItem, IDLE_SLEEP_MS, MAX_ITEM_BYTES, UNSAVED_WORK_GRACE_MS, type Session } from "../src/do/session";
import { exitFailure, START_TIMEOUT_MS } from "../src/do/workspace";
import { sha256Hex } from "../src/lib/crypto";
import { uuidv7 } from "../src/lib/ids";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, mockGitHub, ofType, openSocket, postJson, teamOrg, twoUsers, type TestSocket } from "./helpers";

let a: TokenResponse;
let b: TokenResponse;
beforeEach(async () => {
  ({ a, b } = await twoUsers(mockGitHub()));
});
afterEach(() => vi.restoreAllMocks());

const body = { repoUrl: "https://github.com/acme/widgets.git", branch: "mx/cloud-1", task: "Write the changelog" };

const get = async (path: string, token: string) => {
  const res = await api(path, authed(token));
  return { status: res.status, body: await res.json<any>() };
};
const post = async (path: string, payload: unknown, token: string) => {
  const res = await postJson(path, payload, token);
  return { status: res.status, body: await res.json<any>() };
};

async function create(token = a.accessToken, extra: Record<string, unknown> = {}) {
  const res = await post("/v1/cloud/workspaces", { ...body, ...extra }, token);
  expect(res.status).toBe(201);
  return res.body.workspace as { id: string; sessionId: string; state: string; failure?: { code: string } };
}

/**
 * Stands in for a container runtime on this workspace's DO instance: launches succeed and the
 * env the container would get is captured (the plaintext secret and the connect URL).
 */
async function fakeRuntime(id: string): Promise<Record<string, string>[]> {
  const launches: Record<string, string>[] = [];
  await runInDurableObject(env.WORKSPACE.get(env.WORKSPACE.idFromName(id)), (instance: Workspace) => {
    instance.launchContainer = async (_id: string, e: Record<string, string>) => {
      launches.push(e);
    };
  });
  return launches;
}

/** A fake container: connects with the secret and speaks the container side of the protocol. */
async function fakeContainer(sessionId: string, secret: string): Promise<TestSocket> {
  const { res, socket } = await openSocket(`/v1/cloud/sessions/${sessionId}/connect`, secret);
  expect(res.status).toBe(101);
  await socket!.next(ofType("welcome"));
  return socket!;
}

async function claim(socket: TestSocket, id: string) {
  socket.send({ type: "claimed", id });
  return socket.next((m) => m.type === "claimed" && m.id === id);
}

let eventSeq = 0;
function events(socket: TestSocket, evs: { type: string; payload: unknown }[], items: unknown[] = []) {
  socket.send({ type: "events", events: evs.map((e) => ({ eventId: `ev-${++eventSeq}`, ts: Date.now(), ...e })), items });
  return socket.next(ofType("watermark"));
}

describe("Session inbox", () => {
  async function session() {
    const sessionId = uuidv7();
    const s = env.SESSION.get(env.SESSION.idFromName(sessionId));
    await s.init({ sessionId, workspaceId: uuidv7() });
    await s.setContainerSecret(await sha256Hex("mxw_inbox"), 1);
    return { s, sessionId };
  }

  it("delivers steers at once and queued messages one at a time after the turn", async () => {
    const { s, sessionId } = await session();
    const q1 = (await s.enqueue({ text: "first", mode: "queue" })).messageId;
    const q2 = (await s.enqueue({ text: "second", mode: "queue" })).messageId;
    const st = (await s.enqueue({ text: "steer now", mode: "steer" })).messageId;
    expect((await s.messages()).map((m) => m.state)).toEqual(["queued", "queued", "queued"]);

    const c = await fakeContainer(sessionId, "mxw_inbox");
    // The steer goes first, then the oldest queued message (the agent is idle).
    expect(await c.next(ofType("message"))).toEqual({ type: "message", id: st, text: "steer now", mode: "steer" });
    expect(await c.next(ofType("message"))).toEqual({ type: "message", id: q1, text: "first", mode: "queue" });
    expect(await claim(c, q1)).toEqual({ type: "claimed", id: q1, ok: true });
    expect(await claim(c, st)).toEqual({ type: "claimed", id: st, ok: true });
    // A claim is idempotent for the container that made it (its confirmation may have been lost);
    // anyone else's claim is refused, and so are unknown and undelivered ids.
    expect(await claim(c, q1)).toEqual({ type: "claimed", id: q1, ok: true });
    expect(await s.claim(q1, 2)).toEqual({ ok: false, code: "ALREADY_CLAIMED" });
    expect(await claim(c, q2)).toEqual({ type: "claimed", id: q2, ok: false, code: "NOT_DELIVERED" });
    expect(await claim(c, "nope")).toEqual({ type: "claimed", id: "nope", ok: false, code: "NOT_FOUND" });
    expect((await s.info()).status).toBe("working");

    // While working, the next queued message waits; a steer still goes at once.
    const st2 = (await s.enqueue({ text: "and this", mode: "steer" })).messageId;
    expect(await c.next(ofType("message"))).toMatchObject({ id: st2, mode: "steer" });
    expect(c.pending().filter((m) => m.type === "message")).toEqual([]);

    // The turn ends: q2 goes out.
    await events(c, [{ type: "status", payload: { status: "idle" } }]);
    expect(await c.next(ofType("message"))).toMatchObject({ id: q2, text: "second" });
    expect((await s.messages()).map((m) => [m.text, m.state])).toEqual([
      ["first", "claimed"],
      ["second", "delivered"],
      ["steer now", "claimed"],
      ["and this", "delivered"],
    ]);
  });

  it("delivers unclaimed messages again after a reconnect and never redelivers claimed ones", async () => {
    const { s, sessionId } = await session();
    const m1 = (await s.enqueue({ text: "one", mode: "queue" })).messageId;
    let c = await fakeContainer(sessionId, "mxw_inbox");
    expect(await c.next(ofType("message"))).toMatchObject({ id: m1 });
    // The socket drops before the claim.
    c.ws.close(1000, "bye");
    c = await fakeContainer(sessionId, "mxw_inbox");
    expect(await c.next(ofType("message"))).toMatchObject({ id: m1 });
    expect(await claim(c, m1)).toMatchObject({ ok: true });
    await events(c, [{ type: "status", payload: { status: "idle" } }]);
    c.ws.close(1000, "bye");
    c = await fakeContainer(sessionId, "mxw_inbox");
    await events(c, [{ type: "sdk", payload: {} }]);
    expect(c.pending().filter((m) => m.type === "message")).toEqual([]);
  });

  it("replaces an older container connection; its claims lose to the first", async () => {
    const { s, sessionId } = await session();
    const old = await fakeContainer(sessionId, "mxw_inbox");
    const m1 = (await s.enqueue({ text: "x", mode: "queue" })).messageId;
    await old.next(ofType("message"));
    const fresh = await fakeContainer(sessionId, "mxw_inbox");
    expect((await old.closed).code).toBe(4409);
    expect(await fresh.next(ofType("message"))).toMatchObject({ id: m1 });
    expect(await claim(fresh, m1)).toMatchObject({ ok: true });
    expect(await s.claim(m1)).toEqual({ ok: false, code: "ALREADY_CLAIMED" });
  });

  it("serves items by revision with after, and adds the user's messages itself", async () => {
    const { s, sessionId } = await session();
    const read = async (after: number): Promise<{ items: any[]; revision: number }> => (await s.readItems(after)) as unknown as { items: any[]; revision: number };
    const m1 = (await s.enqueue({ text: "hello", mode: "queue" })).messageId;
    const first = await read(0);
    expect(first.items).toEqual([expect.objectContaining({ kind: "user", id: m1, text: "hello", delivery: "queued" })]);
    expect(first.revision).toBe(1);

    const c = await fakeContainer(sessionId, "mxw_inbox");
    await c.next(ofType("message"));
    await claim(c, m1);
    const wm = await events(c, [{ type: "sdk", payload: { n: 1 } }], [
      { kind: "assistant", id: "a1", ts: 2, text: "Hi" },
      { kind: "tool", id: "t1", ts: 3, name: "Bash", summary: "ls", input: { command: "ls" }, status: "running" },
    ]);
    expect(wm).toMatchObject({ type: "watermark", head: 1, revision: 4 });
    const second = await read(first.revision);
    expect(second.items.map((i) => [i.id, i.kind])).toEqual([
      [m1, "user"],
      ["a1", "assistant"],
      ["t1", "tool"],
    ]);
    expect(second.items[0]).toMatchObject({ delivery: "sent" });
    // An update moves only that item past the cursor.
    await events(c, [], [{ kind: "tool", id: "t1", ts: 3, name: "Bash", summary: "ls", input: { command: "ls" }, status: "done", output: "a b" }]);
    const third = await read(second.revision);
    expect(third.items).toEqual([expect.objectContaining({ id: "t1", status: "done", output: "a b" })]);
    expect((await read(third.revision)).items).toEqual([]);
    // A cursor from elsewhere (ahead of this session) comes back lower: start over.
    expect((await read(10_000)).revision).toBe(third.revision);
    // A malformed frame writes nothing.
    c.send({ type: "events", events: [], items: [{ kind: "assistant" }] });
    expect(await c.next(ofType("error"))).toMatchObject({ code: "INVALID_EVENTS" });
    expect((await s.info()).itemsRevision).toBe(third.revision);
  });
});

describe("cloud workspace routes", () => {
  it("runs a workspace end to end with a fake container", async () => {
    const ws = await create();
    expect(ws).toMatchObject({ state: "failed", failure: { code: "CONTAINERS_UNAVAILABLE" } });
    // Without a runtime, wake refuses with the code; the workspace stays failed.
    const refused = await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    expect(refused).toMatchObject({ status: 409, body: { error: { code: "CONTAINERS_UNAVAILABLE" } } });

    const launches = await fakeRuntime(ws.id);
    const woke = await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    expect(woke).toMatchObject({ status: 200, body: { workspace: { state: "starting" } } });
    expect(woke.body.workspace.failure).toBeUndefined();
    const launch = launches.at(-1)!;
    expect(launch).toMatchObject({ MX_AGENT_MODE: "cloud", MX_WORKSPACE_ID: ws.id, MX_SESSION_ID: ws.sessionId, MX_REPO_URL: body.repoUrl, MX_BRANCH: body.branch });
    expect(launch.MX_CONNECT_URL).toBe(`wss://api.multiplex.build/v1/cloud/sessions/${ws.sessionId}/connect`);
    expect(launch.MX_WORKSPACE_SECRET).toMatch(/^mxw_/);

    // A wrong secret is refused; the right one connects and the workspace runs.
    expect((await openSocket(`/v1/cloud/sessions/${ws.sessionId}/connect`, "mxw_wrong")).res.status).toBe(401);
    const c = await fakeContainer(ws.sessionId, launch.MX_WORKSPACE_SECRET!);
    expect((await get(`/v1/cloud/workspaces/${ws.id}`, a.accessToken)).body.workspace.state).toBe("running");

    // The task is the first message.
    const task = await c.next(ofType("message"));
    expect(task).toMatchObject({ text: body.task, mode: "queue" });
    expect(await claim(c, task.id)).toMatchObject({ ok: true });
    await events(c, [{ type: "status", payload: { status: "working" } }], [{ kind: "assistant", id: "a1", ts: Date.now(), text: "On it." }]);

    const items = await get(`/v1/cloud/sessions/${ws.sessionId}/items`, a.accessToken);
    expect(items.status).toBe(200);
    expect(items.body.items.map((i: any) => [i.kind, i.text])).toEqual([
      ["user", body.task],
      ["assistant", "On it."],
    ]);
    expect(items.body.status).toBe("working");
    const cursor = items.body.revision;
    expect((await get(`/v1/cloud/sessions/${ws.sessionId}/items?after=${cursor}`, a.accessToken)).body.items).toEqual([]);

    // A steer reaches the working agent at once; a queued message waits for the turn to end.
    const steer = await post(`/v1/cloud/workspaces/${ws.id}/messages`, { text: "Also update the README", mode: "steer" }, a.accessToken);
    expect(steer.status).toBe(201);
    expect(await c.next(ofType("message"))).toMatchObject({ id: steer.body.messageId, mode: "steer" });
    const queued = await post(`/v1/cloud/workspaces/${ws.id}/messages`, { text: "Then open a PR" }, a.accessToken);
    expect(c.pending().filter((m) => m.type === "message")).toEqual([]);
    await events(c, [{ type: "status", payload: { status: "idle" } }], [{ kind: "assistant", id: "a2", ts: Date.now(), text: "Done." }]);
    expect(await c.next(ofType("message"))).toMatchObject({ id: queued.body.messageId, mode: "queue", text: "Then open a PR" });

    const later = await get(`/v1/cloud/sessions/${ws.sessionId}/items?after=${cursor}`, a.accessToken);
    expect(later.body.items.map((i: any) => i.id)).toEqual([steer.body.messageId, queued.body.messageId, "a2"]);
    expect(later.body.items.find((i: any) => i.id === steer.body.messageId)).toMatchObject({ delivery: "queued" });
    expect(later.body.revision).toBeGreaterThan(cursor);
  });

  it("lists, sleeps, wakes and archives, with the documented refusals", async () => {
    const ws = await create();
    const listed = await get("/v1/cloud/workspaces", a.accessToken);
    expect(listed.body.workspaces.map((w: any) => w.id)).toContain(ws.id);
    expect((await get(`/v1/cloud/workspaces?orgId=${a.user.id}`, a.accessToken)).body.workspaces.map((w: any) => w.id)).toContain(ws.id);

    // A failed workspace can't sleep.
    expect(await post(`/v1/cloud/workspaces/${ws.id}/sleep`, {}, a.accessToken)).toMatchObject({ status: 409, body: { error: { code: "INVALID_STATE" } } });

    const launches = await fakeRuntime(ws.id);
    await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    const c = await fakeContainer(ws.sessionId, launches.at(-1)!.MX_WORKSPACE_SECRET!);
    const slept = await post(`/v1/cloud/workspaces/${ws.id}/sleep`, {}, a.accessToken);
    expect(slept).toMatchObject({ status: 200, body: { workspace: { state: "sleeping" } } });
    expect(await c.closed).toMatchObject({ code: 1000 });
    // Sleeping again is a no-op.
    expect((await post(`/v1/cloud/workspaces/${ws.id}/sleep`, {}, a.accessToken)).body.workspace.state).toBe("sleeping");

    // A message to a sleeping workspace waits in the inbox and wakes it.
    expect((await post(`/v1/cloud/workspaces/${ws.id}/messages`, { text: "wake up" }, a.accessToken)).status).toBe(201);
    await vi.waitFor(async () => expect((await get(`/v1/cloud/workspaces/${ws.id}`, a.accessToken)).body.workspace.state).toBe("starting"));
    expect(launches).toHaveLength(2);
    expect(launches[1]!.MX_WORKSPACE_SECRET).not.toBe(launches[0]!.MX_WORKSPACE_SECRET);
    // The old secret no longer connects.
    expect((await openSocket(`/v1/cloud/sessions/${ws.sessionId}/connect`, launches[0]!.MX_WORKSPACE_SECRET)).res.status).toBe(401);

    const archived = await post(`/v1/cloud/workspaces/${ws.id}/archive`, {}, a.accessToken);
    expect(archived).toMatchObject({ status: 200, body: { workspace: { state: "archived" } } });
    expect((await post(`/v1/cloud/workspaces/${ws.id}/archive`, {}, a.accessToken)).status).toBe(200);
    for (const [path, payload] of [
      ["messages", { text: "hi" }],
      ["wake", {}],
      ["sleep", {}],
    ] as const) {
      expect(await post(`/v1/cloud/workspaces/${ws.id}/${path}`, payload, a.accessToken), path).toMatchObject({
        status: 409,
        body: { error: { code: "ARCHIVED" } },
      });
    }
    expect((await openSocket(`/v1/cloud/sessions/${ws.sessionId}/connect`, launches[1]!.MX_WORKSPACE_SECRET)).res.status).toBe(401);
  });

  it("sleeps a running workspace after 5 idle minutes", async () => {
    const ws = await create();
    const launches = await fakeRuntime(ws.id);
    await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    const c = await fakeContainer(ws.sessionId, launches.at(-1)!.MX_WORKSPACE_SECRET!);
    const task = await c.next(ofType("message"));
    await claim(c, task.id);
    await events(c, [{ type: "status", payload: { status: "idle" } }]);
    const s = env.SESSION.get(env.SESSION.idFromName(ws.sessionId));
    await runInDurableObject(s, (_i: Session, state) => {
      state.storage.sql.exec("UPDATE kv SET value = ? WHERE key = 'lastActivityAt'", JSON.stringify(Date.now() - IDLE_SLEEP_MS - 1));
    });
    await runDurableObjectAlarm(s);
    expect(await c.closed).toMatchObject({ code: 1000 });
    expect((await get(`/v1/cloud/workspaces/${ws.id}`, a.accessToken)).body.workspace.state).toBe("sleeping");
  });

  it("validates messages", async () => {
    const ws = await create();
    for (const payload of [{ text: "" }, { text: "   " }, { text: "x", mode: "now" }, { text: "x", extra: 1 }, {}]) {
      expect((await post(`/v1/cloud/workspaces/${ws.id}/messages`, payload, a.accessToken)).status, JSON.stringify(payload)).toBe(400);
    }
    expect((await get(`/v1/cloud/sessions/${ws.sessionId}/items?after=-1`, a.accessToken)).status).toBe(400);
  });

  it("is visible to the org's members and 404 to everyone else", async () => {
    const mine = await create();
    for (const path of [`/v1/cloud/workspaces/${mine.id}`, `/v1/cloud/sessions/${mine.sessionId}/items`]) {
      expect((await get(path, b.accessToken)).status, path).toBe(404);
    }
    for (const action of ["sleep", "wake", "archive"]) {
      expect((await post(`/v1/cloud/workspaces/${mine.id}/${action}`, {}, b.accessToken)).status, action).toBe(404);
    }
    expect((await post(`/v1/cloud/workspaces/${mine.id}/messages`, { text: "hi" }, b.accessToken)).status).toBe(404);
    expect((await get("/v1/cloud/workspaces", b.accessToken)).body.workspaces.map((w: any) => w.id)).not.toContain(mine.id);
    expect((await get(`/v1/cloud/workspaces?orgId=${a.user.id}`, b.accessToken)).status).toBe(404);
    expect((await get(`/v1/cloud/workspaces/not-a-uuid`, a.accessToken)).status).toBe(404);

    // In a team org, every member sees and can message it.
    const org = await teamOrg(a, [b]);
    const shared = await create(a.accessToken, { orgId: org.id });
    expect((await get(`/v1/cloud/workspaces/${shared.id}`, b.accessToken)).status).toBe(200);
    expect((await get(`/v1/cloud/workspaces?orgId=${org.id}`, b.accessToken)).body.workspaces.map((w: any) => w.id)).toEqual([shared.id]);
    expect((await post(`/v1/cloud/workspaces/${shared.id}/messages`, { text: "from b" }, b.accessToken)).status).toBe(201);
    expect((await get(`/v1/cloud/sessions/${shared.sessionId}/items`, b.accessToken)).body.items.map((i: any) => i.text)).toEqual([body.task, "from b"]);
  });

  it("refuses connect-back without the secret", async () => {
    const ws = await create();
    expect((await openSocket(`/v1/cloud/sessions/${ws.sessionId}/connect`)).res.status).toBe(401);
    expect((await openSocket(`/v1/cloud/sessions/${ws.sessionId}/connect`, "mxw_guess")).res.status).toBe(401);
  });
});

describe("container generations and failures", () => {
  /** A workspace running on a fake runtime with its task claimed. */
  async function running() {
    const ws = await create();
    const launches = await fakeRuntime(ws.id);
    await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    const c = await fakeContainer(ws.sessionId, launches.at(-1)!.MX_WORKSPACE_SECRET!);
    const task = await c.next(ofType("message"));
    expect(await claim(c, task.id)).toMatchObject({ ok: true });
    await events(c, [{ type: "status", payload: { status: "working" } }]);
    return { ws, launches, c, task };
  }
  const session = (id: string) => env.SESSION.get(env.SESSION.idFromName(id));
  const workspace = (id: string) => env.WORKSPACE.get(env.WORKSPACE.idFromName(id));

  it("delivers queued messages to the container that wakes after a sleep mid-turn", async () => {
    const { ws, launches, c } = await running();
    // A message queued while the agent works waits for the turn.
    const queued = await post(`/v1/cloud/workspaces/${ws.id}/messages`, { text: "next" }, a.accessToken);
    expect(c.pending().filter((m) => m.type === "message")).toEqual([]);
    // Sleep while the turn runs: the container is gone and so is its turn.
    expect((await post(`/v1/cloud/workspaces/${ws.id}/sleep`, {}, a.accessToken)).status).toBe(200);
    expect(await c.closed).toMatchObject({ code: 1000 });
    expect((await session(ws.sessionId).info()).status).toBe("idle");
    const items = await get(`/v1/cloud/sessions/${ws.sessionId}/items`, a.accessToken);
    expect(items.body.status).toBe("idle");

    await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    const fresh = await fakeContainer(ws.sessionId, launches.at(-1)!.MX_WORKSPACE_SECRET!);
    expect(await fresh.next(ofType("message"))).toMatchObject({ id: queued.body.messageId, text: "next", mode: "queue" });
  });

  it("resets a status left working by an earlier container on connect, and sends the conversation as context", async () => {
    const { ws, launches, c } = await running();
    await events(c, [], [{ kind: "assistant", id: "a1", ts: Date.now(), text: "Reading the code." }]);
    // The container dies without a word; the Worker stops it and relaunches (a new generation).
    await runInDurableObject(session(ws.sessionId), (_i: Session, state) => {
      state.storage.sql.exec("UPDATE kv SET value = ? WHERE key = 'status'", JSON.stringify("working"));
    });
    c.ws.close(1000, "bye");
    await workspace(ws.id).transition("failed", { code: "X", message: "x" });
    await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    const queued = await post(`/v1/cloud/workspaces/${ws.id}/messages`, { text: "carry on" }, a.accessToken);
    const { res, socket } = await openSocket(`/v1/cloud/sessions/${ws.sessionId}/connect`, launches.at(-1)!.MX_WORKSPACE_SECRET!);
    expect(res.status).toBe(101);
    const welcome = await socket!.next(ofType("welcome"));
    expect(welcome.context).toContain(`User: ${body.task}`);
    expect(welcome.context).toContain("Assistant: Reading the code.");
    expect(welcome.context).not.toContain("carry on");
    expect(await socket!.next(ofType("message"))).toMatchObject({ id: queued.body.messageId });
  });

  it("records a container exit as failed with a plain reason, and ignores an older generation", async () => {
    const { ws, c } = await running();
    const gen = (await session(ws.sessionId).info()).containerGeneration;
    // An exit of an older container changes nothing.
    expect(await workspace(ws.id).containerExited(gen - 1, "Container exited with code 1")).toMatchObject({ state: "running" });
    const failed = await workspace(ws.id).containerExited(gen, "Error: Container exited with unexpected exit code: 75");
    expect(failed).toMatchObject({ state: "failed", failure: { code: "CONTAINER_EXITED" } });
    expect(failed!.failure!.message).toMatch(/couldn't be cloned/);
    expect(await c.closed).toMatchObject({ code: 1011 });
    expect((await session(ws.sessionId).info()).status).toBe("idle");
    expect((await get(`/v1/cloud/workspaces/${ws.id}`, a.accessToken)).body.workspace).toMatchObject({ state: "failed", failure: { code: "CONTAINER_EXITED" } });
    // Wake tries again.
    expect((await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken)).body.workspace.state).toBe("starting");

    expect(exitFailure("exit code 65").message).toMatch(/branch/);
    expect(exitFailure("exit code 70").message).toMatch(/restarts/);
    expect(exitFailure("boom")).toEqual({ code: "CONTAINER_EXITED", message: "The container stopped unexpectedly." });
  });

  it("keeps each container's changes after it is gone, for members only", async () => {
    const { ws, launches, c } = await running();
    const patch = "diff --git a/README.md b/README.md\n--- a/README.md\n+++ b/README.md\n@@ -1 +1 @@\n-hi\n+hello\n";
    c.send({ type: "changes", patch, base: "abc123", truncated: false, files: [{ path: "README.md", additions: 1, deletions: 1 }] });
    expect(await c.next(ofType("changesSaved"))).toEqual({ type: "changesSaved" });
    expect((await get(`/v1/cloud/sessions/${ws.sessionId}/items`, a.accessToken)).body.changes).toMatchObject({ files: 1, additions: 1, deletions: 1 });
    // Malformed changes are refused.
    c.send({ type: "changes", patch: 1, files: [] });
    expect(await c.next(ofType("error"))).toMatchObject({ code: "INVALID_CHANGES" });

    // The container goes away (sleep); the changes stay. A new container's changes are kept too.
    await post(`/v1/cloud/workspaces/${ws.id}/sleep`, {}, a.accessToken);
    await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken);
    const fresh = await fakeContainer(ws.sessionId, launches.at(-1)!.MX_WORKSPACE_SECRET!);
    fresh.send({ type: "changes", patch: "", base: "def456", truncated: true, files: [{ path: "big.bin", additions: 0, deletions: 0, binary: true }] });
    await fresh.next(ofType("changesSaved"));
    const res = await get(`/v1/cloud/workspaces/${ws.id}/changes`, a.accessToken);
    expect(res.status).toBe(200);
    expect(res.body.runs.map((r: any) => [r.base, r.truncated, r.files.length])).toEqual([
      ["def456", true, 1],
      ["abc123", false, 1],
    ]);
    expect(res.body.runs[1].patch).toBe(patch);
    expect(res.body.runs[0].generation).toBeGreaterThan(res.body.runs[1].generation);
    expect((await get(`/v1/cloud/workspaces/${ws.id}/changes`, b.accessToken)).status).toBe(404);
  });

  it("fails a workspace whose container never connects back", async () => {
    const ws = await create();
    await fakeRuntime(ws.id);
    expect((await post(`/v1/cloud/workspaces/${ws.id}/wake`, {}, a.accessToken)).body.workspace.state).toBe("starting");
    const stub = workspace(ws.id);
    // Not yet due: nothing happens.
    await runDurableObjectAlarm(stub);
    expect((await stub.get())!.state).toBe("starting");
    await runInDurableObject(stub, async (_i: Workspace, state) => {
      const w = (await state.storage.get<{ startedAt: number }>("workspace"))!;
      w.startedAt = Date.now() - START_TIMEOUT_MS - 1;
      await state.storage.put("workspace", w);
      await state.storage.setAlarm(Date.now());
    });
    await runDurableObjectAlarm(stub);
    expect(await stub.get()).toMatchObject({ state: "failed", failure: { code: "CONTAINER_START_TIMEOUT" } });
  });

  it("fails a workspace whose setup throws instead of leaving it initializing", async () => {
    const id = uuidv7();
    const stub = workspace(id);
    await runInDurableObject(stub, (instance: Workspace) => {
      (instance as unknown as { session: () => unknown }).session = () => ({
        init: async () => {
          throw new Error("session down");
        },
      });
    });
    const ws = await stub.create({ id, orgId: a.user.id, createdBy: a.user.id, repoUrl: body.repoUrl, branch: body.branch, task: body.task, sessionId: uuidv7() });
    expect(ws).toMatchObject({ state: "failed", failure: { code: "CREATE_FAILED" } });
  });
});

describe("frames and items", () => {
  it("cuts oversized items and events instead of refusing the frame", async () => {
    const sessionId = uuidv7();
    const s = env.SESSION.get(env.SESSION.idFromName(sessionId));
    await s.init({ sessionId, workspaceId: uuidv7() });
    await s.setContainerSecret(await sha256Hex("mxw_big"), 1);
    const m = (await s.enqueue({ text: "go", mode: "queue" })).messageId;
    const c = await fakeContainer(sessionId, "mxw_big");
    await c.next(ofType("message"));
    await claim(c, m);
    const huge = "x".repeat(MAX_ITEM_BYTES + 1000);
    const wm = await events(
      c,
      [
        { type: "session.message", payload: { blob: "y".repeat(260 * 1024) } },
        { type: "status", payload: { status: "idle" } },
      ],
      [
        { kind: "tool", id: "w1", ts: 1, name: "Write", summary: "big.txt", input: { file_path: "/w/big.txt", content: huge }, status: "done", output: huge },
        { kind: "assistant", id: "a1", ts: 2, text: "Wrote it." },
      ],
    );
    expect(wm).toMatchObject({ type: "watermark", head: 2 });
    const info = await s.info();
    expect(info.status).toBe("idle");
    const read = (await s.readItems(0)) as unknown as { items: any[] };
    const tool = read.items.find((i) => i.id === "w1");
    expect(tool).toMatchObject({ kind: "tool", name: "Write", truncated: true, outputTruncated: true, input: { file_path: "/w/big.txt" } });
    expect(JSON.stringify(tool).length).toBeLessThanOrEqual(MAX_ITEM_BYTES);
    expect(read.items.find((i) => i.id === "a1")).toMatchObject({ text: "Wrote it." });
    const evs = await s.readEvents(0);
    expect(JSON.parse(evs.events[0]!.payloadJson)).toEqual({ truncated: true, bytes: expect.any(Number) });
    expect(fitItem({ kind: "assistant", id: "small", ts: 1, text: "hi" }).json).toBe('{"kind":"assistant","id":"small","ts":1,"text":"hi"}');
  });

  it("keeps a workspace with unsaved work awake, within limits", async () => {
    const sessionId = uuidv7();
    const s = env.SESSION.get(env.SESSION.idFromName(sessionId));
    await s.init({ sessionId, workspaceId: uuidv7() });
    await s.setContainerSecret(await sha256Hex("mxw_dirty"), 1);
    const c = await fakeContainer(sessionId, "mxw_dirty");
    await events(c, [{ type: "checkout", payload: { dirty: true, unpushedCommits: 2 } }]);
    expect((await s.info()).checkout).toMatchObject({ dirty: true, unpushedCommits: 2 });
    expect(((await s.readItems(0)) as unknown as { checkout: unknown }).checkout).toEqual({ dirty: true, unpushedCommits: 2 });
    const age = (ms: number) =>
      runInDurableObject(s, (_i: Session, state) => {
        state.storage.sql.exec("UPDATE kv SET value = ? WHERE key = 'lastActivityAt'", JSON.stringify(Date.now() - ms));
      });
    await age(IDLE_SLEEP_MS + 1);
    await runDurableObjectAlarm(s);
    expect((await s.info()).sleeping).toBe(false);
    await age(UNSAVED_WORK_GRACE_MS + 1);
    await runDurableObjectAlarm(s);
    expect((await s.info()).sleeping).toBe(true);
  });
});
