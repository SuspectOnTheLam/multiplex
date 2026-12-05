import { describe, expect, it } from "vitest";
import {
  decodeChunks,
  detectLocalUrls,
  stripAnsi,
  tailLines,
} from "./terminal-output.js";

function chunk(text: string) {
  let binary = "";
  for (const byte of new TextEncoder().encode(text)) {
    binary += String.fromCharCode(byte);
  }
  return { dataBase64: btoa(binary) };
}

describe("decodeChunks", () => {
  it("joins UTF-8 split across chunks", () => {
    const bytes = new TextEncoder().encode("héllo");
    const first = {
      dataBase64: btoa(String.fromCharCode(...bytes.slice(0, 2))),
    };
    const second = { dataBase64: btoa(String.fromCharCode(...bytes.slice(2))) };
    expect(decodeChunks([first, second])).toBe("héllo");
    expect(decodeChunks([chunk("a"), chunk("b")])).toBe("ab");
  });
});

describe("stripAnsi and tailLines", () => {
  it("drops colour codes and keeps the last lines", () => {
    expect(stripAnsi("\u001b[32mready\u001b[0m")).toBe("ready");
    expect(tailLines("a\nb\r\nc\n\n", 2)).toEqual(["b", "c"]);
  });

  it("keeps only what follows a carriage return, like a terminal", () => {
    expect(tailLines("progress 10%\rprogress 100%\ndone", 5)).toEqual([
      "progress 100%",
      "done",
    ]);
  });
});

describe("detectLocalUrls", () => {
  it("finds local dev server URLs once per port", () => {
    expect(
      detectLocalUrls(
        [
          "  \u001b[32m➜\u001b[0m  Local:   http://localhost:5173/",
          "listening on http://0.0.0.0:3000.",
          "again http://127.0.0.1:5173/app",
          "remote https://example.com:8443/",
        ].join("\n"),
      ),
    ).toEqual([
      { url: "http://localhost:3000", port: 3000 },
      { url: "http://localhost:5173/", port: 5173 },
    ]);
  });

  it("ignores invalid ports", () => {
    expect(detectLocalUrls("http://localhost:99999")).toEqual([]);
  });
});
