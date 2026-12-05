// Native helper tools, compiled on demand from bench/tools/ into <data>/tools/
// (never committed): proctree (whole-tree memory/CPU with responsible-pid
// attribution), sysstate (thermal state + Low Power Mode), disclaim (exec as
// its own responsible process; windowed tier). Rebuilt when the source changes.
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { BENCH, DATA, sh } from "./common.ts";

const SOURCES: Record<
  string,
  { src: string; build: (src: string, out: string) => [string, string[]] }
> = {
  proctree: {
    src: "tools/proctree.swift",
    build: (s, o) => ["swiftc", ["-O", "-o", o, s]],
  },
  sysstate: {
    src: "tools/sysstate.swift",
    build: (s, o) => ["swiftc", ["-O", "-o", o, s]],
  },
  disclaim: {
    src: "tools/disclaim.c",
    build: (s, o) => ["cc", ["-O2", "-o", o, s]],
  },
};

const cache = new Map<string, string>();
export function tool(name: keyof typeof SOURCES | string): string {
  const hit = cache.get(name);
  if (hit) return hit;
  const spec = SOURCES[name];
  if (!spec) throw new Error(`unknown tool ${name}`);
  const src = join(BENCH, spec.src);
  const hash = createHash("sha256")
    .update(readFileSync(src))
    .digest("hex")
    .slice(0, 12);
  const dir = join(DATA, "tools");
  const out = join(dir, name);
  const stamp = join(dir, `${name}.srchash`);
  if (
    !existsSync(out) ||
    !existsSync(stamp) ||
    readFileSync(stamp, "utf8") !== hash
  ) {
    mkdirSync(dir, { recursive: true });
    const [cmd, args] = spec.build(src, out);
    sh(cmd, args, { timeout: 300_000 });
    writeFileSync(stamp, hash);
  }
  cache.set(name, out);
  return out;
}
