import { describe, expect, it } from "vitest";
import { inheritedCompileCacheArgs } from "./compile-cache-args.js";

const IMPORT =
  'data:text/javascript,import{enableCompileCache,flushCompileCache,constants}from"node:module";enableCompileCache?.()';

describe("inheritedCompileCacheArgs", () => {
  it("keeps only the compile cache bootstrap from the parent's node flags", () => {
    expect(
      inheritedCompileCacheArgs([
        "--use-env-proxy",
        "--import",
        "tsx",
        "--import",
        IMPORT,
        "--inspect",
      ]),
    ).toEqual(["--import", IMPORT]);
  });

  it("accepts the --import= form", () => {
    expect(inheritedCompileCacheArgs([`--import=${IMPORT}`])).toEqual([
      "--import",
      IMPORT,
    ]);
  });

  it("returns nothing when the parent runs without the bootstrap", () => {
    expect(inheritedCompileCacheArgs([])).toEqual([]);
    expect(
      inheritedCompileCacheArgs(["--import", "data:text/javascript,0"]),
    ).toEqual([]);
    expect(inheritedCompileCacheArgs(["--import"])).toEqual([]);
  });
});
