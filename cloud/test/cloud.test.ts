import { createExecutionContext, runDurableObjectAlarm, runInDurableObject } from "cloudflare:test";
import { env } from "cloudflare:workers";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { app } from "../src/index";
import { canTransition, deriveTitle, launchFailure, TRANSITIONS, WORKSPACE_STATES, type Workspace } from "../src/do/workspace";
import { IDLE_SLEEP_MS, type Session } from "../src/do/session";
import { sha256Hex } from "../src/lib/crypto";
import { uuidv7 } from "../src/lib/ids";
import type { TokenResponse } from "../src/routes/auth";
import { api, authed, mockGitHub, newGitHubUser, ofType, ORIGIN, openSocket, postJson, signIn } from "./helpers";

let me: TokenResponse;
beforeEach(async () => {
  me = await signIn(mockGitHub());
});
afterEach(() => vi.restoreAllMocks());

const body = { repoUrl: "https://github.com/acme/widgets.git", branch: "main", task: "Add a README" };

describe("cloud workspaces (create and read)", () => {
  it("answers 501 NOT_ENABLED unless CLOUD_WORKSPACES=on", async () => {
    const req = new Request(`${ORIGIN}/v1/cloud/workspaces`, {
      method: "POST",
      headers: { Authorization: `Bearer ${me.accessToken}`, "Content-Type": "application/json" },
      body: JSON.stringify(body),
    });
    const res = await app.fetch(req, { ...env, CLOUD_WORKSPACES: "off" }, createExecutionContext());
    expect(res.status).toBe(501);
    expect(await res.json()).toEqual({ error: { code: "NOT_ENABLED", message: "Cloud workspaces are not enabled on this server." } });
  });

  it("creates a Workspace DO and its Session DO; without containers it is failed with CONTAINERS_UNAVAILABLE", async () => {
    const res = await postJson("/v1/cloud/workspaces", body, me.accessToken);
    expect(res.status).toBe(201);
    const { workspace } = await res.json<any>();
    expect(workspace).toMatchObject({
      orgId: me.user.id,
      createdBy: me.user.id,
      repoUrl: body.repoUrl,
      branch: "main",
      task: "Add a README",
      title: "Add a README",
      state: "failed",
      failure: { code: "CONTAINERS_UNAVAILABLE" },
    });
    expect(workspace.revision).toBeUndefined();
    const row = await env.DB.prepare("SELECT * FROM cloud_workspaces WHERE id = ?").bind(workspace.id).first<any>();
    expect(row).toMatchObject({ org_id: me.user.id, created_by: me.user.id, state: "failed", title: "Add a README", session_id: workspace.sessionId });
    expect(row.updated_at).toBe(workspace.updatedAt);

    const got = await api(`/v1/cloud/workspaces/${workspace.id}`, authed(me.accessToken));
    expect((await got.json<any>()).workspace.id).toBe(workspace.id);

    // The task waits in the inbox as the first message.
    const session = env.SESSION.get(env.SESSION.idFromName(workspace.sessionId));
    expect(await session.info()).toMatchObject({ sessionId: workspace.sessionId, workspaceId: workspace.id, status: "idle", head: 0, queuedMessages: 1 });
    expect((await session.messages()).map((m) => [m.text, m.mode, m.state])).toEqual([["Add a README", "queue", "queued"]]);

    const stranger = await signIn(mockGitHub(), newGitHubUser());
    expect((await api(`/v1/cloud/workspaces/${workspace.id}`, authed(stranger.accessToken))).status).toBe(404);
  });

  it("validates the create body and org membership", async () => {
    expect((await postJson("/v1/cloud/workspaces", { ...body, repoUrl: "git@github.com:a/b.git" }, me.accessToken)).status).toBe(400);
    expect((await postJson("/v1/cloud/workspaces", { ...body, repoUrl: "http://github.com/a/b.git" }, me.accessToken)).status).toBe(400);
    expect((await postJson("/v1/cloud/workspaces", { ...body, task: "  " }, me.accessToken)).status).toBe(400);
    expect((await postJson("/v1/cloud/workspaces", { ...body, model: "bad model" }, me.accessToken)).status).toBe(400);
    for (const branch of ["../etc", "-x", "--upload-pack=evil", ".hidden", "a/.b", "a.lock", "a.lock/b", "a.", "a//b", "a/"]) {
      expect((await postJson("/v1/cloud/workspaces", { ...body, branch }, me.accessToken)).status, branch).toBe(400);
    }
    expect((await postJson("/v1/cloud/workspaces", { ...body, branch: "mx/task-1.2_b", model: "claude-sonnet-4-5" }, me.accessToken)).status).toBe(201);
    expect((await postJson("/v1/cloud/workspaces", { ...body, extra: 1 }, me.accessToken)).status).toBe(400);
    const res = await postJson("/v1/cloud/workspaces", { ...body, orgId: uuidv7() }, me.accessToken);
    expect(res.status).toBe(404);
    expect((await res.json<any>()).error.code).toBe("ORG_NOT_FOUND");
  });

  it("derives titles from the task, else the repository and branch", () => {
    expect(deriveTitle("\n  Fix the login bug  \nmore", "https://x/a.git", "main")).toBe("Fix the login bug");
    expect(deriveTitle("x".repeat(100), "https://x/a.git", "main")).toHaveLength(80);
    expect(deriveTitle("", "https://github.com/acme/widgets.git", "dev")).toBe("widgets · dev");
  });
});

describe("Workspace DO lifecycle", () => {
  it("allows exactly the documented transitions", () => {
    for (const from of WORKSPACE_STATES) for (const to of WORKSPACE_STATES) expect(canTransition(from, to)).toBe(TRANSITIONS[from].includes(to));
    expect(canTransition("initializing", "running")).toBe(false);
    expect(canTransition("archived", "starting")).toBe(false);
    expect(TRANSITIONS.archived).toEqual([]);
  });

  it("walks starting → running ↔ sleeping → archived and rejects illegal moves", async () => {
    const id = uuidv7();
    const ws = env.WORKSPACE.get(env.WORKSPACE.idFromName(id));
    const created = await ws.create({ id, orgId: me.user.id, createdBy: me.user.id, repoUrl: body.repoUrl, branch: "main", task: "", sessionId: uuidv7() });
    expect(created).toMatchObject({ state: "failed", failure: { code: "CONTAINERS_UNAVAILABLE" }, title: "widgets · main" });
    expect(String(await ws.transition("running").then(() => "resolved", (e: unknown) => e))).toMatch(/INVALID_STATE/);
    expect((await ws.transition("starting")).state).toBe("starting");
    const failed = await ws.transition("failed", { code: "CONTAINER_START_FAILED", message: "exit 1" });
    expect(failed.failure).toEqual({ code: "CONTAINER_START_FAILED", message: "exit 1" });
    const retried = await ws.transition("starting");
    expect(retried.failure).toBeUndefined();
    expect((await ws.transition("running")).state).toBe("running");
    const slept = await ws.sleep();
    expect(slept).toMatchObject({ ok: true, workspace: { state: "sleeping" } });
    const archived = await ws.archive();
    expect(archived).toMatchObject({ ok: true, workspace: { state: "archived" } });
    expect(archived.ok && archived.workspace.updatedAt).toBeGreaterThan(created.updatedAt);
    expect(await ws.sleep()).toMatchObject({ ok: false, code: "ARCHIVED" });
    expect(await ws.wake()).toMatchObject({ ok: false, code: "ARCHIVED" });
    // Idempotent create returns the existing record.
    expect((await ws.create({ id, orgId: "x", createdBy: "x", repoUrl: "x", branch: "x", task: "", sessionId: "x" })).state).toBe("archived");
  });

  it("records a missing container runtime as CONTAINERS_UNAVAILABLE, other launch errors as CONTAINER_START_FAILED", async () => {
    const id = uuidv7();
    const stub = env.WORKSPACE.get(env.WORKSPACE.idFromName(id));
    await stub.create({ id, orgId: me.user.id, createdBy: me.user.id, repoUrl: body.repoUrl, branch: "main", task: "", sessionId: uuidv7() });
    // With the flag on, WorkspaceContainer itself has no container attached in tests.
    const w = await runInDurableObject(stub, async (instance: Workspace) => {
      (instance as unknown as { env: typeof env }).env = { ...env, CLOUD_CONTAINERS: "on" };
      return instance.wake();
    });
    expect(w).toMatchObject({ ok: true, workspace: { state: "failed", failure: { code: "CONTAINERS_UNAVAILABLE" } } });
    expect(launchFailure(new Error("boom"))).toEqual({ code: "CONTAINER_START_FAILED", message: "boom" });
    expect(launchFailure(new Error("CONTAINERS_UNAVAILABLE: none")).code).toBe("CONTAINERS_UNAVAILABLE");
  });
});

describe("Session DO", () => {
  async function newSession() {
    const sessionId = uuidv7();
    const s = env.SESSION.get(env.SESSION.idFromName(sessionId));
    await s.init({ sessionId, workspaceId: uuidv7() });
    return { s, sessionId };
  }

  it("keeps an idempotent event log head", async () => {
    const { s } = await newSession();
    const ev = (n: number) => ({ eventId: `e${n}`, type: "sdk", payload: { n }, ts: n });
    expect(await s.appendEvents([ev(1), ev(2)])).toEqual({ head: 2, accepted: 2 });
    expect(await s.appendEvents([ev(2), ev(3)])).toEqual({ head: 3, accepted: 1 });
    const read = await s.readEvents(1);
    expect(read.events.map((e) => e.eventId)).toEqual(["e2", "e3"]);
    expect(read.events[0]).toEqual({ idx: 2, eventId: "e2", type: "sdk", payloadJson: '{"n":2}', ts: 2 });
  });

  it("resolves interactions first-claim-wins with attribution", async () => {
    const { s } = await newSession();
    await s.setStatus("working");
    const info = await s.openInteraction({ interactionId: "i1", type: "permission", interaction: { toolName: "Bash" } });
    expect(info).toMatchObject({ status: "needsPermission", pendingInteractions: 1 });
    expect(String(await s.setStatus("idle").then(() => "resolved", (e: unknown) => e))).toMatch(/pending interactions/);

    const [a, b] = await Promise.all([
      s.resolveInteraction("i1", { decision: "allow", by: { clientKind: "app", name: "Mac" } }),
      s.resolveInteraction("i1", { decision: "deny", by: { clientKind: "relay", name: "Phone" } }),
    ]);
    expect(a).toEqual({ ok: true });
    expect(b).toEqual({ ok: false, code: "ALREADY_RESOLVED", by: { clientKind: "app", name: "Mac" } });
    expect(await s.info()).toMatchObject({ status: "working", pendingInteractions: 0 });
    expect(await s.resolveInteraction("missing", { decision: "allow", by: { clientKind: "app", name: "Mac" } })).toEqual({
      ok: false,
      code: "NOT_FOUND",
    });
  });

  it("sleeps after 5 idle minutes, but not while work or a question is pending", async () => {
    const { s } = await newSession();
    const age = async (ms: number) =>
      runInDurableObject(s, (_i: Session, state) => {
        state.storage.sql.exec("UPDATE kv SET value = ? WHERE key = 'lastActivityAt'", JSON.stringify(Date.now() - ms));
      });

    await s.openInteraction({ interactionId: "q", type: "question", interaction: {} });
    await age(IDLE_SLEEP_MS + 1);
    await runDurableObjectAlarm(s);
    expect((await s.info()).sleeping).toBe(false);

    await s.resolveInteraction("q", { decision: "answer", by: { clientKind: "app", name: "Mac" } });
    await s.setStatus("idle");
    await age(IDLE_SLEEP_MS - 60_000);
    await runDurableObjectAlarm(s);
    expect((await s.info()).sleeping).toBe(false);

    await age(IDLE_SLEEP_MS + 1);
    await runDurableObjectAlarm(s);
    expect((await s.info()).sleeping).toBe(true);
  });

  it("accepts the container connect-back only with the workspace secret", async () => {
    const { s, sessionId } = await newSession();
    await s.setContainerSecret(await sha256Hex("mxw_secret"), 1);
    const bad = await openSocket(`/v1/cloud/sessions/${sessionId}/connect`, "mxw_wrong");
    expect(bad.res.status).toBe(401);
    expect((await openSocket(`/v1/cloud/sessions/${sessionId}/connect`)).res.status).toBe(401);

    const { res, socket } = await openSocket(`/v1/cloud/sessions/${sessionId}/connect`, "mxw_secret");
    expect(res.status).toBe(101);
    expect(await socket!.next(ofType("welcome"))).toEqual({ type: "welcome", head: 0, revision: 0 });
    socket!.send({ type: "events", events: [{ eventId: "c1", type: "sdk", payload: {}, ts: 1 }] });
    expect(await socket!.next()).toEqual({ type: "watermark", head: 1, revision: 0 });
  });
});
