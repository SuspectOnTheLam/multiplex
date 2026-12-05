// The fake provider for streaming / thread metrics (M6, M8 pool, windowed M6a/M7):
// the repository's tests/scripted-echo-provider bridge (directives such as
// `stream:<chunks>:<intervalMs>`) plus bench/plugins/scripted-echo-provider/{server.ts,
// package.json}, assembled per contestant under <data>/plugins/<contestant>/ (a
// path install builds into the plugin folder, so contestants never share a build).
// A small patch adds the `stamp` directive (each streamed chunk carries its
// emission time as ⟦S<epoch ms>⟧) for the windowed delta-to-paint metric; if the
// upstream bridge changed so that the patch no longer applies, `stamp` is simply
// unavailable and the plain `stream:` directive still works.
import {
  cpSync,
  existsSync,
  mkdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { BENCH, DATA, REPO } from "./common.ts";

const SRC = () => join(REPO, "tests/scripted-echo-provider");

function patchStamp(file: string): boolean {
  let s = readFileSync(file, "utf8");
  const steps: [string, string][] = [
    [
      "stream: { chunks: number; intervalMs: number } | null;",
      "stream: { chunks: number; intervalMs: number; stamp?: boolean } | null;",
    ],
    [
      "stream: { chunks: number; intervalMs: number },",
      "stream: { chunks: number; intervalMs: number; stamp?: boolean },",
    ],
    [
      "const chunk = `Streamed chunk ${sent}.\\n`;",
      "const chunk = stream.stamp === true ? `Streamed chunk ${sent} \\u27e6S${Date.now()}\\u27e7.\\n` : `Streamed chunk ${sent}.\\n`;",
    ],
  ];
  steps.push([
    "intervalMs: Number(streamMatch[2]),",
    "intervalMs: Number(streamMatch[2]),\n            stamp: /(?:^|\\s)stamp(?:\\s|$)/u.test(inputText),",
  ]);
  for (const [a, b] of steps) {
    if (!s.includes(a)) return false;
    s = s.replace(a, b);
  }
  writeFileSync(file, s);
  return true;
}

/** Assemble (once per contestant) and return the plugin folder for `POST /plugins/install {source: "path:<dir>"}`. */
export function echoPluginDir(contestant: string): {
  dir: string;
  stamp: boolean;
} {
  const dir = join(DATA, "plugins", contestant, "scripted-echo-provider");
  const marker = join(dir, ".bench-assembled.json");
  if (existsSync(marker))
    return { dir, ...JSON.parse(readFileSync(marker, "utf8")) };
  const src = SRC();
  if (!existsSync(join(src, "src/provider-bridge.ts")))
    throw new Error(`scripted echo provider not found at ${src}`);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  cpSync(join(src, "src"), join(dir, "src"), { recursive: true });
  cpSync(join(src, "host.ts"), join(dir, "host.ts"));
  for (const f of ["server.ts", "package.json"])
    cpSync(join(BENCH, "plugins/scripted-echo-provider", f), join(dir, f));
  let stamp = false;
  try {
    stamp = patchStamp(join(dir, "src/provider-bridge.ts"));
  } catch {
    stamp = false;
  }
  if (!stamp)
    cpSync(
      join(src, "src/provider-bridge.ts"),
      join(dir, "src/provider-bridge.ts"),
    ); // unpatched
  // dependencies resolved from the repository (no network): the SDK and zod
  mkdirSync(join(dir, "node_modules/@get-bb"), { recursive: true });
  symlinkSync(
    join(REPO, "packages/plugin-sdk"),
    join(dir, "node_modules/@get-bb/plugin-sdk"),
  );
  const zod = join(src, "node_modules/zod");
  if (existsSync(zod))
    symlinkSync(realpathSync(zod), join(dir, "node_modules/zod"));
  writeFileSync(marker, JSON.stringify({ stamp }));
  return { dir, stamp };
}
