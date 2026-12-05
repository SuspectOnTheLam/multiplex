import { realpath } from "node:fs/promises";
import { tmpdir } from "node:os";
import { StringDecoder } from "node:string_decoder";
import { describe, expect, it } from "vitest";
import {
  getNativeState,
  type MxBbNativeAddon,
  type NativePty,
  type NativePtyExit,
} from "../src/index.js";

const state = getNativeState({ fresh: true });
const addon = state.addon as MxBbNativeAddon;
const hasPty = state.capabilities.pty;

function nodePtyRoundTrip(chunks: readonly Buffer[]): Buffer {
  const decoder = new StringDecoder("utf8");
  const parts = chunks.map((chunk) =>
    Buffer.from(decoder.write(chunk), "utf8"),
  );
  parts.push(Buffer.from(decoder.end(), "utf8"));
  return Buffer.concat(parts);
}

function seededRandom(seed: number): () => number {
  let x = seed >>> 0;
  return () => {
    x ^= x << 13;
    x >>>= 0;
    x ^= x >>> 17;
    x ^= x << 5;
    x >>>= 0;
    return x / 0x1_0000_0000;
  };
}

const FRAGMENTS = [
  "a",
  "plain ascii ",
  "\u001b[31mred\u001b[0m",
  "é",
  "€",
  "😀",
  "中文",
  "\r\n",
].map((text) => Buffer.from(text, "utf8"));

function randomBytes(random: () => number, length: number): Buffer {
  const parts: Buffer[] = [];
  let size = 0;
  while (size < length) {
    const pick = random();
    let part: Buffer;
    if (pick < 0.55) {
      part =
        FRAGMENTS[Math.floor(random() * FRAGMENTS.length)] ?? FRAGMENTS[0]!;
    } else if (pick < 0.75) {
      const valid = FRAGMENTS[3 + Math.floor(random() * 4)] ?? FRAGMENTS[3]!;
      part = valid.subarray(0, 1 + Math.floor(random() * (valid.length - 1)));
    } else {
      part = Buffer.from([Math.floor(random() * 256)]);
    }
    parts.push(part);
    size += part.length;
  }
  return Buffer.concat(parts);
}

function splitRandomly(random: () => number, data: Buffer): Buffer[] {
  const chunks: Buffer[] = [];
  let offset = 0;
  while (offset < data.length) {
    const size = 1 + Math.floor(random() * 9);
    chunks.push(data.subarray(offset, offset + size));
    offset += size;
  }
  return chunks;
}

interface PtyRun {
  output: Buffer;
  exit: NativePtyExit;
}

function runPty(
  file: string,
  args: string[],
  options: { cwd?: string; env?: string[]; input?: string } = {},
): Promise<PtyRun> {
  return new Promise((resolve, reject) => {
    const chunks: Buffer[] = [];
    const timeout = setTimeout(() => {
      pty.close();
      reject(new Error(`pty timed out: ${Buffer.concat(chunks).toString()}`));
    }, 10_000);
    const pty: NativePty = addon.ptySpawn!(
      {
        file,
        args,
        env: options.env ?? ["PATH=/usr/bin:/bin", "LANG=en_US.UTF-8"],
        cwd: options.cwd ?? "/",
        cols: 80,
        rows: 24,
      },
      () => {
        for (;;) {
          const chunk = pty.takeOutput(64 * 1024);
          if (chunk === null) break;
          chunks.push(chunk);
        }
        const exit = pty.takeExit();
        if (exit !== null) {
          clearTimeout(timeout);
          pty.close();
          resolve({ output: Buffer.concat(chunks), exit });
        }
      },
    );
    if (options.input !== undefined) {
      pty.write(Buffer.from(options.input, "utf8"));
    }
  });
}

describe.skipIf(!hasPty)("pty: utf8 sanitizer", () => {
  it("matches node-pty's StringDecoder round trip on random streams", () => {
    const Sanitizer = addon.Utf8Sanitizer!;
    for (let seed = 1; seed <= 300; seed += 1) {
      const random = seededRandom(seed);
      const data = randomBytes(random, 50 + Math.floor(random() * 400));
      const chunks = splitRandomly(random, data);
      const sanitizer = new Sanitizer();
      const outputs = chunks.map((chunk) => sanitizer.push(chunk));
      outputs.push(sanitizer.finish());
      for (const output of outputs) {
        expect(Buffer.from(output.toString("utf8"), "utf8")).toEqual(output);
      }
      expect(Buffer.concat(outputs), `seed ${seed}`).toEqual(
        nodePtyRoundTrip(chunks),
      );
    }
  });

  it("matches on every single-byte value and every two-byte split", () => {
    const Sanitizer = addon.Utf8Sanitizer!;
    for (let a = 0; a < 256; a += 1) {
      for (const b of [0x41, 0x80, 0x9f, 0xa0, 0xbf, 0xc0, 0xe0, 0xf0, 0xff]) {
        const chunks = [Buffer.from([a]), Buffer.from([b, 0x80, 0x80, 0x41])];
        const sanitizer = new Sanitizer();
        const output = Buffer.concat([
          ...chunks.map((chunk) => sanitizer.push(chunk)),
          sanitizer.finish(),
        ]);
        expect(output, `${a} ${b}`).toEqual(nodePtyRoundTrip(chunks));
      }
    }
  });
});

describe.skipIf(!hasPty)("pty: ptySpawn", () => {
  it("runs a command, reports node-pty exit codes and sanitizes output", async () => {
    const run = await runPty("sh", [
      "-c",
      "printf 'ok \\377 \\342\\202'; sleep 0.05; printf '\\254\\n'; exit 7",
    ]);
    expect(run.output.toString("utf8")).toBe("ok � €\r\n");
    expect(run.exit).toEqual({ exitCode: 7, signal: 0 });
  });

  it("reports a terminating signal with exit code 0", async () => {
    const run = await runPty("sh", ["-c", "kill -TERM $$"]);
    expect(run.exit).toEqual({ exitCode: 0, signal: 15 });
  });

  it("passes argv, env and cwd, and writes input", async () => {
    const cwd = await realpath(tmpdir());
    const run = await runPty(
      "/bin/sh",
      ["-c", 'read line; printf "%s|%s|%s\\n" "$line" "$MX_TEST" "$(pwd -P)"'],
      {
        cwd,
        env: ["PATH=/usr/bin:/bin", "MX_TEST=yes"],
        input: "typed\r",
      },
    );
    expect(run.output.toString("utf8")).toContain(`typed|yes|${cwd}\r\n`);
  });

  it("rejects invalid sizes and missing programs", () => {
    const spawn = (file: string, cols: number) =>
      addon.ptySpawn!(
        {
          file,
          args: [],
          env: ["PATH=/usr/bin:/bin"],
          cwd: "/",
          cols,
          rows: 24,
        },
        () => {},
      );
    expect(() => spawn("sh", 0)).toThrow();
    expect(() => spawn("definitely-not-a-program-mx", 80)).toThrow();
  });
});
