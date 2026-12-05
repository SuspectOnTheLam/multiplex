// Datasets: built on demand into <data>/ (gitignored), never committed.
//
//   runtime templates  <data>/datasets/<contestant>/<id>   (each contestant migrates its own DB on
//                      a first start, then the same deterministic seeder fills it, so both sides
//                      hold the same content and neither pays a migration inside a timed window)
//     DS-0         empty data dir, first-started once (DB migrated, host enrolled, bb-community catalog off)
//     DS-A         perf fixture: 12 projects, 1,200 threads, ~400k events (repo seeder seed-perf-db.ts, seed 1)
//     DS-A-tiny    2 projects, 20 threads, ~2k events
//     DS-B         one thread with 10,000 messages (5,000 turns, 2..6 tool items each; seed/seed-huge-thread.mts)
//     DS-B-tools   one thread, 2,000 turns with the stock 8..60 event budget and item mix
//     DS-B-tiny    one thread, 50 turns
//   repositories       <data>/repos/<name>                 (each with a local bare "origin": no network at run time)
//     DS-C1  bb       this repository at the upstream base commit in datasets.lock (offline clone)
//     DS-C2  vscode   VS Code at the pinned tag (shallow clone; the only network step, seed time only)
//     DS-C3  vscode-bigdiff  DS-C2 + seed/make-big-diff.py (2,000 files edited, 500 untracked, 1 binary)
//     DS-C*-tiny  tiny / tiny-bigdiff  seed/make-tiny-repo.py (400 files) + a 150-file diff
//   PTY payloads       <data>/pty/                         (seed/gen-pty.py)
//     DS-D       p1.txt 256 MiB text, p2.ansi 64 MiB SGR log, p1-small.txt 8 MiB, p2-small.ansi 4 MiB
//     DS-D-tiny  p1-tiny.txt 1 MiB
//   DS-F (streaming) is built inside each run (fake provider threads on DS-0).
import { spawnSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";
import {
  BENCH,
  DATA,
  NODE,
  REPO,
  ensureFakeHome,
  gitRev,
  log,
  sh,
  shOk,
  sleep,
} from "./common.ts";
import { start, type ContestantId } from "./contestants.ts";
import { disableCommunityCatalog } from "./bbapi.ts";

const LOCK = JSON.parse(readFileSync(join(BENCH, "datasets.lock"), "utf8"));

export const TEMPLATE_IDS = [
  "DS-0",
  "DS-A",
  "DS-A-tiny",
  "DS-B",
  "DS-B-tools",
  "DS-B-tiny",
] as const;
export const REPO_FOR: Record<string, string> = {
  "DS-C1": "bb",
  "DS-C2": "vscode",
  "DS-C3": "vscode-bigdiff",
  "DS-C1-tiny": "tiny",
  "DS-C2-tiny": "tiny",
  "DS-C3-tiny": "tiny-bigdiff",
};
/** --tiny: smoke-sized stand-in for each full dataset */
export const TINY: Record<string, string> = {
  "DS-A": "DS-A-tiny",
  "DS-B": "DS-B-tiny",
  "DS-B-tools": "DS-B-tiny",
  "DS-C1": "DS-C1-tiny",
  "DS-C2": "DS-C2-tiny",
  "DS-C3": "DS-C3-tiny",
  "DS-D": "DS-D-tiny",
};
export const tinyOf = (ds: string) => TINY[ds] ?? ds;

export const templateDir = (c: ContestantId, ds: string) =>
  join(DATA, "datasets", c, ds);
export const repoDir = (name: string) => join(DATA, "repos", name);
export const ptyDir = () => join(DATA, "pty");

export function manifest(c: ContestantId, ds: string): any {
  const p = join(templateDir(c, ds), "manifest.json");
  return existsSync(p) ? JSON.parse(readFileSync(p, "utf8")) : null;
}

function cloneTree(src: string, dest: string): void {
  rmSync(dest, { recursive: true, force: true });
  mkdirSync(join(dest, ".."), { recursive: true });
  // APFS clonefile when possible (instant, no extra disk); plain copy elsewhere
  if (shOk("cp", ["-c", "-R", src, dest]).code !== 0)
    sh("cp", ["-R", src, dest]);
}

/** Rewrite absolute paths stored in bb.db (project sources, environments) from one data dir to another. */
export function relocateDb(dir: string, from: string, to: string): void {
  const db = new DatabaseSync(join(dir, "bb.db"));
  db.exec("BEGIN");
  for (const [t, col] of [
    ["project_sources", "path"],
    ["environments", "path"],
  ]) {
    db.prepare(
      `UPDATE ${t} SET ${col} = replace(${col}, ?, ?) WHERE instr(${col}, ?) > 0`,
    ).run(from, to, from);
  }
  db.exec("COMMIT");
  db.close();
}

const JUNK = [".bench", "logs", ".first-start.log"];

/** Clone the contestant's template to `dest` and relocate absolute paths. */
export async function prepareDataDir(
  c: ContestantId,
  ds: string,
  dest: string,
): Promise<string> {
  await ensureTemplate(c, ds);
  const src = templateDir(c, ds);
  cloneTree(src, dest);
  for (const j of JUNK) rmSync(join(dest, j), { recursive: true, force: true });
  relocateDb(dest, src, dest);
  return dest;
}

/** A private working copy of a DS-C repo for one run (independent .git). */
export async function prepareRepo(ds: string, dest: string): Promise<string> {
  const name = REPO_FOR[ds];
  if (!name) throw new Error(`no repository for dataset ${ds}`);
  await ensureRepo(name);
  cloneTree(repoDir(name), dest);
  return dest;
}

// ------------------------------------------------------------------ builders

/** First start on an empty dir: migrations, host enrolment, community catalog off; then stop. */
async function firstStart(c: ContestantId, dir: string): Promise<void> {
  mkdirSync(dir, { recursive: true });
  const inst = await start(c, dir, { waitHost: true, readyTimeoutMs: 300_000 });
  try {
    const st = await disableCommunityCatalog({ url: inst.url });
    if (st >= 400 && st !== 404) log(`warn: PATCH bb-community -> ${st}`);
    await sleep(1500);
  } finally {
    await inst.stop();
  }
}

function runSeeder(args: string[], label: string): string {
  const r = spawnSync(
    NODE,
    ["--conditions=source", "--import", "tsx", ...args],
    {
      cwd: REPO,
      encoding: "utf8",
      maxBuffer: 256 << 20,
      env: {
        ...process.env,
        HOME: ensureFakeHome(),
        NODE_ENV: "development",
        BB_TELEMETRY: "false",
        TURBO_TELEMETRY_DISABLED: "1",
        BENCH_REPO: REPO,
      },
    },
  );
  if (r.status !== 0)
    throw new Error(
      `${label} failed (${r.status}): ${(r.stderr || r.stdout).slice(-1500)}`,
    );
  return r.stdout;
}

function counts(dir: string): Record<string, number> {
  const db = new DatabaseSync(join(dir, "bb.db"), { readOnly: true });
  const q = (s: string) => Number((db.prepare(s).get() as any)?.n ?? 0);
  const out = {
    projects: q("select count(*) n from projects where kind = 'standard'"),
    threads: q("select count(*) n from threads"),
    events: q("select count(*) n from events"),
    maxEventsPerThread: q(
      "select max(c) n from (select count(*) c from events group by thread_id)",
    ),
  };
  db.close();
  return out;
}

const building = new Map<string, Promise<void>>();
export function ensureTemplate(c: ContestantId, ds: string): Promise<void> {
  const key = `${c}/${ds}`;
  if (existsSync(join(templateDir(c, ds), "manifest.json")))
    return Promise.resolve();
  if (!building.has(key))
    building.set(
      key,
      buildTemplate(c, ds).finally(() => building.delete(key)),
    );
  return building.get(key)!;
}

async function buildTemplate(c: ContestantId, ds: string): Promise<void> {
  if (!(TEMPLATE_IDS as readonly string[]).includes(ds))
    throw new Error(
      `unknown runtime dataset ${ds} (one of ${TEMPLATE_IDS.join(", ")})`,
    );
  const dest = templateDir(c, ds),
    tmp = dest + ".tmp";
  rmSync(tmp, { recursive: true, force: true });
  log(`seed: building ${c}/${ds} (first start of ${c})`);
  const t0 = Date.now();
  await firstStart(c, tmp);
  let recipe = "first start (empty)",
    result: unknown = null;
  const lock = LOCK[ds];
  if (ds === "DS-A" || ds === "DS-A-tiny") {
    recipe = `packages/scripts/src/commands/seed-perf-db.ts --projects ${lock.projects} --threads ${lock.threads} --events ${lock.events} --seed ${lock.seed}`;
    log(`seed: ${recipe}`);
    // without --reset: the fixture attaches to the host enrolled by the first start
    runSeeder(
      [
        "packages/scripts/src/commands/seed-perf-db.ts",
        "--data-dir",
        tmp,
        "--projects",
        String(lock.projects),
        "--threads",
        String(lock.threads),
        "--events",
        String(lock.events),
        "--seed",
        String(lock.seed),
      ],
      "seed-perf-db",
    );
  } else if (ds.startsWith("DS-B")) {
    recipe = `bench/seed/seed-huge-thread.mts --turns ${lock.turns} --items-per-turn ${lock.itemsPerTurn} --seed ${lock.seed}`;
    log(`seed: ${recipe}`);
    const out = runSeeder(
      [
        join(BENCH, "seed/seed-huge-thread.mts"),
        "--data-dir",
        tmp,
        "--turns",
        String(lock.turns),
        "--items-per-turn",
        String(lock.itemsPerTurn),
        "--seed",
        String(lock.seed),
      ],
      "seed-huge-thread",
    );
    result = JSON.parse(out.trim().split("\n").pop()!);
  }
  for (const j of JUNK) rmSync(join(tmp, j), { recursive: true, force: true });
  const m = {
    dataset: ds,
    contestant: c,
    recipe,
    result,
    counts: counts(tmp),
    seededWith: { repo: gitRev(REPO) },
    seedSeconds: Math.round((Date.now() - t0) / 1000),
    createdAt: new Date().toISOString(),
  };
  writeFileSync(join(tmp, "manifest.json"), JSON.stringify(m, null, 1));
  rmSync(dest, { recursive: true, force: true });
  renameSync(tmp, dest);
  relocateDb(dest, tmp, dest);
  log(
    `seed: ${c}/${ds} done in ${m.seedSeconds} s ${JSON.stringify(m.counts)}`,
  );
}

function git(dir: string, ...args: string[]) {
  return sh("git", ["-C", dir, ...args]);
}
function py(script: string, ...args: string[]) {
  const r = spawnSync("python3", ["-I", join(BENCH, "seed", script), ...args], {
    encoding: "utf8",
    maxBuffer: 64 << 20,
  });
  if (r.status !== 0) throw new Error(`${script}: ${r.stderr.slice(-1000)}`);
  return r.stdout;
}

/** give a repo a local bare origin so fetches / worktree creation never touch the network */
function localOrigin(dir: string): void {
  const bare = dir + "-origin.git";
  rmSync(bare, { recursive: true, force: true });
  sh("git", ["clone", "-q", "--bare", "--local", dir, bare]);
  shOk("git", ["-C", dir, "remote", "remove", "origin"]);
  git(dir, "remote", "add", "origin", bare);
  git(dir, "fetch", "-q", "origin");
  const branch = git(dir, "rev-parse", "--abbrev-ref", "HEAD").trim();
  git(dir, "branch", "-q", "-u", `origin/${branch}`);
}

function writeRepoManifest(name: string): void {
  const d = repoDir(name);
  const m = {
    repo: name,
    head: git(d, "rev-parse", "HEAD").trim(),
    trackedFiles: git(d, "ls-files").split("\n").filter(Boolean).length,
    statusLines: git(d, "status", "--porcelain", "--untracked-files=all")
      .split("\n")
      .filter(Boolean).length,
    createdAt: new Date().toISOString(),
  };
  writeFileSync(
    join(DATA, "repos", `${name}.manifest.json`),
    JSON.stringify(m, null, 1),
  );
  log(`seed: repo ${name} ${JSON.stringify(m)}`);
}

export async function ensureRepo(name: string): Promise<void> {
  const d = repoDir(name);
  if (
    existsSync(join(DATA, "repos", `${name}.manifest.json`)) &&
    existsSync(join(d, ".git"))
  )
    return;
  mkdirSync(join(DATA, "repos"), { recursive: true });
  rmSync(d, { recursive: true, force: true });
  const env = {
    GIT_AUTHOR_NAME: "bench",
    GIT_AUTHOR_EMAIL: "bench@example.invalid",
    GIT_COMMITTER_NAME: "bench",
    GIT_COMMITTER_EMAIL: "bench@example.invalid",
  };
  if (name === "tiny") {
    py("make-tiny-repo.py", d, "--files", "400", "--seed", "1");
    localOrigin(d);
  } else if (name === "tiny-bigdiff") {
    await ensureRepo("tiny");
    cloneTree(repoDir("tiny"), d);
    log(
      py(
        "make-big-diff.py",
        d,
        "--files",
        "150",
        "--lines",
        "1500",
        "--untracked",
        "20",
        "--binary",
        "1",
        "--seed",
        "1",
        "--min-size",
        "256",
      ).trim(),
    );
  } else if (name === "bb") {
    // DS-C1: this repository at the upstream base commit (offline; never touches the working tree)
    const commit = LOCK["DS-C1"].commit;
    sh("git", ["clone", "-q", "--no-hardlinks", "--no-checkout", REPO, d], {
      env: { ...process.env, ...env },
    });
    git(d, "checkout", "-q", "-B", "main", commit);
    localOrigin(d);
  } else if (name === "vscode") {
    const tag = LOCK["DS-C2"].tag;
    log(`seed: cloning VS Code ${tag} (network; --depth 1)`);
    // git-lfs is not required: LFS filters are disabled in the clone (pointer files stay)
    sh(
      "git",
      [
        "-c",
        "filter.lfs.process=",
        "-c",
        "filter.lfs.smudge=cat",
        "-c",
        "filter.lfs.required=false",
        "clone",
        "-q",
        "--depth",
        "1",
        "--branch",
        tag,
        LOCK["DS-C2"].url,
        d,
      ],
      { env: { ...process.env, GIT_LFS_SKIP_SMUDGE: "1" }, timeout: 3_600_000 },
    );
    for (const [k, v] of [
      ["filter.lfs.process", ""],
      ["filter.lfs.smudge", "cat"],
      ["filter.lfs.clean", "cat"],
      ["filter.lfs.required", "false"],
    ])
      git(d, "config", k, v);
    git(d, "checkout", "-q", "-b", "main");
    localOrigin(d);
  } else if (name === "vscode-bigdiff") {
    await ensureRepo("vscode");
    cloneTree(repoDir("vscode"), d);
    log(
      py(
        "make-big-diff.py",
        d,
        "--files",
        "2000",
        "--lines",
        "50000",
        "--untracked",
        "500",
        "--binary",
        "1",
        "--seed",
        "1",
      ).trim(),
    );
  } else throw new Error(`unknown repo ${name}`);
  writeRepoManifest(name);
}

/** quick-open queries for a DS-C2-like dataset */
export async function queriesFor(ds: string): Promise<string[]> {
  let file = join(BENCH, "queries/paths.txt");
  if (ds.endsWith("-tiny")) {
    file = join(DATA, "queries/paths-tiny.txt");
    if (!existsSync(file)) {
      await ensureRepo("tiny");
      py(
        "make-queries.py",
        repoDir("tiny"),
        file,
        "--count",
        "30",
        "--prefix",
        "src/",
        "--ext",
        ".ts",
      );
    }
  }
  return readFileSync(file, "utf8")
    .split("\n")
    .map((s) => s.trim())
    .filter(Boolean);
}

/** a PTY payload file (generated on first use) */
export function payload(ds: string, name?: string): string {
  const dir = ptyDir();
  const file = name ?? (ds === "DS-D-tiny" ? "p1-tiny.txt" : "p1.txt");
  const p = join(dir, file);
  if (!existsSync(p)) {
    const spec =
      ds === "DS-D-tiny" || file.includes("tiny") ? [`${file}:text:1`] : [];
    log(`seed: PTY payloads ${spec.join(" ") || "(DS-D set)"}`);
    py("gen-pty.py", dir, ...spec);
    if (!existsSync(p)) throw new Error(`payload ${file} was not generated`);
  }
  return p;
}
