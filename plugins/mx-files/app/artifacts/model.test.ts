import { describe, expect, it } from "vitest";
import {
  artifactKind,
  bytesToBase64,
  IMPORT_MAX_BYTES,
  IMPORT_MAX_FILES,
  planImport,
  safeFileName,
  uniqueFileName,
} from "./model.js";

describe("artifactKind", () => {
  it("groups files by extension", () => {
    expect(artifactKind("shot.PNG")).toBe("image");
    expect(artifactKind("report.md")).toBe("document");
    expect(artifactKind("index.html")).toBe("web");
    expect(artifactKind("data.csv")).toBe("data");
    expect(artifactKind("main.rs")).toBe("code");
    expect(artifactKind("Makefile")).toBe("other");
    expect(artifactKind(".env")).toBe("other");
  });
});

describe("file names", () => {
  it("strips folders, control characters and leading dots", () => {
    expect(safeFileName("../../etc/passwd")).toBe("-..-etc-passwd");
    expect(safeFileName("a\u0007b.txt")).toBe("ab.txt");
    expect(safeFileName("...")).toBe("file");
  });

  it("numbers a name that is already taken", () => {
    const taken = new Set(["a.png", "a (2).png", "notes"]);
    expect(uniqueFileName("a.png", taken)).toBe("a (3).png");
    expect(uniqueFileName("notes", taken)).toBe("notes (2)");
    expect(uniqueFileName("b.png", taken)).toBe("b.png");
  });
});

describe("planImport", () => {
  it("skips files over the size cap and past the count cap, naming the rest uniquely", () => {
    const small = (name: string) => new File(["x"], name);
    const big = { name: "big.bin", size: IMPORT_MAX_BYTES + 1 } as File;
    const files = [small("a.txt"), small("a.txt"), big];
    const plan = planImport(files, new Set(["a.txt"]));
    expect(plan.accepted.map((entry) => entry.name)).toEqual([
      "a (2).txt",
      "a (3).txt",
    ]);
    expect(plan.skipped).toEqual([
      { name: "big.bin", reason: "larger than 20 MB" },
    ]);
    const many = Array.from({ length: IMPORT_MAX_FILES + 2 }, (_, index) =>
      small(`f${index}`),
    );
    expect(planImport(many, new Set()).skipped).toHaveLength(2);
  });
});

describe("bytesToBase64", () => {
  it("encodes binary content", () => {
    expect(bytesToBase64(new Uint8Array([0, 255, 104, 105]))).toBe("AP9oaQ==");
    const large = new Uint8Array(100_000).fill(65);
    expect(atob(bytesToBase64(large))).toHaveLength(100_000);
  });
});
