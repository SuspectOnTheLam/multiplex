// Windowed-tier templates, built headlessly (no windows) with each contestant's own runtime:
//   <data>/datasets/<c>/<name>-wui
//     DS-A, DS-B, DS-B-tools (+ -tiny)  <- the headless template of the same name
//     DS-C3 (DS-C3-tiny)  <- DS-0 + the big-diff repo cloned INSIDE the data dir (so per-run
//                            clones relocate it) as a project on the local host, a project-checkout
//                            environment and one fake-provider thread on it => the Diff tab renders
//     DS-F                <- DS-0 + a small repo + 4 fake-provider threads (first turn done) for M6a
//   Every template: onboarding complete, real-provider/account plugins disabled (no agent CLI or
//   account probes), bb-community catalog disabled; DS-C3/DS-F: scripted echo provider installed.
//
//   node windowed/prepare-data.ts [--contestants bb,mx] [--tiny] [DS-A DS-B …]
import {
  existsSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { hr, log, parseArgs, sh, sleep } from "../lib/common.ts";
import {
  addRepo,
  bbJson,
  disableCommunityCatalog,
  echoThread,
  installEcho,
  plugins,
  type Api,
} from "../lib/bbapi.ts";
import {
  prepareDataDir,
  prepareRepo,
  relocateDb,
  templateDir,
  tinyOf,
} from "../lib/datasets.ts";
import { runtime, start, type ContestantId } from "../lib/contestants.ts";

/** plugins that would probe real agent CLIs or accounts; disabled in every UI template */
export const REAL_WORLD_PLUGINS = [
  "provider-claude-code",
  "provider-codex",
  "provider-acp",
  "provider-pi",
  "provider-retry",
  "bb--provider-usage",
  "bb-ai",
  "account-pool",
  "connect",
  "bb-account",
];

async function settlePlugins(inst: Api, timeoutMs = 120_000) {
  const t = hr();
  while (hr() - t < timeoutMs) {
    if (!(await plugins(inst)).some((p: any) => p.status === "starting"))
      return;
    await sleep(500);
  }
}

async function uiCommon(inst: Api): Promise<Record<string, unknown>> {
  const cfg = await bbJson(inst, "GET", "/system/config");
  await bbJson(inst, "PUT", "/settings/general", {
    ...(cfg.generalSettings ?? {}),
    onboardingCompletedAt: "1970-01-01T00:00:00.000Z",
    telemetryEnabled: false,
  });
  await settlePlugins(inst);
  const disabled: Record<string, number> = {};
  for (const id of REAL_WORLD_PLUGINS) {
    let code = 0;
    for (let i = 0; i < 20; i++) {
      const r = await fetch(`${inst.url}/api/v1/plugins/${id}/disable`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: "{}",
      });
      await r.text();
      code = r.status;
      if (r.ok || r.status === 404) break;
      await sleep(1500);
    }
    disabled[id] = code;
  }
  return {
    onboarding: true,
    disabled,
    catalogPatch: await disableCommunityCatalog(inst),
  };
}

async function uiTemplate(
  c: ContestantId,
  name: string,
  srcDs: string,
  extra?: (
    inst: Api & { id: string },
    dir: string,
    pre: Record<string, unknown>,
  ) => Promise<Record<string, unknown>>,
  pre?: (dir: string) => Promise<Record<string, unknown>>,
) {
  const dest = join(templateDir(c, name) + "-wui"),
    tmp = dest + ".tmp";
  log(`[${c}/${name}-wui] from ${srcDs}`);
  await prepareDataDir(c, srcDs, tmp);
  // slow synchronous staging BEFORE the server starts
  const preInfo = pre ? await pre(tmp) : {};
  const inst = await start(c, tmp, { waitHost: true, readyTimeoutMs: 300_000 });
  let info: Record<string, unknown> = {};
  try {
    info = await uiCommon(inst);
    Object.assign(info, preInfo);
    if (extra)
      Object.assign(
        info,
        await extra(
          { url: inst.url, hostId: inst.hostId, id: c },
          tmp,
          preInfo,
        ),
      );
    info.plugins = (await plugins(inst)).map((p: any) => `${p.id}:${p.status}`);
  } finally {
    await inst.stop();
  }
  for (const j of [".bench", "logs"])
    rmSync(join(tmp, j), { recursive: true, force: true });
  const mf = join(templateDir(c, srcDs), "manifest.json");
  const m = existsSync(mf) ? JSON.parse(readFileSync(mf, "utf8")) : {};
  writeFileSync(
    join(tmp, "manifest.json"),
    JSON.stringify(
      {
        ...m,
        derivedFrom: `${c}/${srcDs}`,
        windowed: {
          ...info,
          runtime: runtime(c).version,
          at: new Date().toISOString(),
        },
      },
      null,
      1,
    ),
  );
  rmSync(dest, { recursive: true, force: true });
  renameSync(tmp, dest);
  relocateDb(dest, tmp, dest);
  log(`[${c}/${name}-wui] -> ${dest}`);
}

function gitInit(repo: string) {
  sh("/bin/sh", [
    "-c",
    `mkdir -p "$0" && cd "$0" && git init -q --initial-branch=main && printf 'x\\n' > a.txt && git add a.txt && git -c user.name=b -c user.email=b@x.invalid commit -q -m init`,
    repo,
  ]);
}

const { opts, cmd, rest } = parseArgs(process.argv.slice(2));
const tiny = !!opts.tiny;
const cs = (
  opts.contestants ? String(opts.contestants).split(",") : ["bb", "mx"]
) as ContestantId[];
const names = [cmd, ...rest].filter(Boolean);
const want = names.length
  ? names
  : ["DS-A", "DS-B", "DS-B-tools", "DS-C3", "DS-F"];

const builders: Record<string, (c: ContestantId) => Promise<void>> = {
  "DS-A": (c) =>
    uiTemplate(
      c,
      tiny ? tinyOf("DS-A") : "DS-A",
      tiny ? tinyOf("DS-A") : "DS-A",
    ),
  "DS-B": (c) =>
    uiTemplate(
      c,
      tiny ? tinyOf("DS-B") : "DS-B",
      tiny ? tinyOf("DS-B") : "DS-B",
    ),
  "DS-B-tools": async (c) => {
    if (!tiny) await uiTemplate(c, "DS-B-tools", "DS-B-tools");
  },
  "DS-C3": (c) => {
    const ds = tiny ? "DS-C3-tiny" : "DS-C3";
    return uiTemplate(
      c,
      ds,
      "DS-0",
      async (inst, dir) => {
        const echo = await installEcho(inst);
        const { projectId, envId } = await addRepo(
          inst,
          join(dir, "repo-bigdiff"),
          "bigdiff",
        );
        const threadId = await echoThread(inst, projectId, envId, "bench diff");
        return {
          echoInstallMs: Math.round(echo.ms),
          projectId,
          envId,
          threadId,
        };
      },
      async (dir) => {
        const repo = await prepareRepo(ds, join(dir, "repo-bigdiff"));
        const files = sh("git", [
          "-C",
          repo,
          "status",
          "--porcelain",
          "--untracked-files=all",
        ])
          .split("\n")
          .filter(Boolean).length;
        return { repo: "repo-bigdiff", changedFiles: files };
      },
    );
  },
  "DS-F": (c) =>
    uiTemplate(c, "DS-F", "DS-0", async (inst, dir) => {
      const repo = join(dir, "repo-f");
      gitInit(repo);
      const echo = await installEcho(inst);
      const { projectId, envId } = await addRepo(inst, repo, "dsf");
      const threadIds: string[] = [];
      for (let i = 0; i < 4; i++)
        threadIds.push(await echoThread(inst, projectId, envId, `stream ${i}`));
      return {
        echoInstallMs: Math.round(echo.ms),
        stamp: echo.stamp,
        projectId,
        envId,
        threadIds,
      };
    }),
};

for (const c of cs) {
  if (!runtime(c).available) {
    log(`skip ${c}: ${runtime(c).why}`);
    continue;
  }
  for (const n of want) {
    const b = builders[n];
    if (!b) {
      log(`unknown template ${n}`);
      process.exitCode = 1;
      continue;
    }
    const t = hr();
    try {
      await b(c);
      log(`[${c}/${n}] done in ${Math.round((hr() - t) / 1000)} s`);
    } catch (e: any) {
      log(`[${c}/${n}] FAILED: ${e?.stack ?? e}`);
      process.exitCode = 1;
    }
  }
}
