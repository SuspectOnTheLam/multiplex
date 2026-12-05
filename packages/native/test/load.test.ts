import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, it, vi } from "vitest";
import {
  NATIVE_MODULE_NAMES,
  disabledNativeModules,
  getNativeCapabilities,
  getNativeState,
  isNativeDisabled,
  loadNative,
  loadNativeModule,
  nativeAddonCandidates,
  nativeAddonFileName,
  preferUnpackedAsarPath,
  resolveNativeTriple,
} from "../src/index.js";

let scratch = "";

beforeAll(async () => {
  scratch = await mkdtemp(join(tmpdir(), "mx-native-load-"));
});

afterAll(async () => {
  await rm(scratch, { force: true, recursive: true });
});

function expectNoCapabilities(flags: Record<string, boolean>) {
  for (const name of NATIVE_MODULE_NAMES) {
    expect(flags[name]).toBe(false);
  }
}

describe("MX_NATIVE switches", () => {
  it("treats 0/false/off/no as disabled", () => {
    for (const value of ["0", "false", "OFF", " no "]) {
      expect(isNativeDisabled({ MX_NATIVE: value })).toBe(true);
    }
    for (const value of [undefined, "1", "true", ""]) {
      expect(isNativeDisabled({ MX_NATIVE: value })).toBe(false);
    }
  });

  it("parses MX_NATIVE_DISABLE into module names", () => {
    expect([
      ...disabledNativeModules({ MX_NATIVE_DISABLE: "pty, Git,unknown" }),
    ]).toEqual(["pty", "git"]);
    expect(disabledNativeModules({}).size).toBe(0);
  });

  it("MX_NATIVE=0 returns null without touching the disk", () => {
    const logger = vi.fn();
    const candidate = join(scratch, "never-read.node");
    const state = getNativeState({
      env: { MX_NATIVE: "0" },
      candidates: [candidate],
      logger,
      fresh: true,
    });
    expect(state.addon).toBeNull();
    expect(state.reason).toBe("disabled");
    expectNoCapabilities({ ...state.capabilities });
    expect(
      loadNative({ env: { MX_NATIVE: "0" }, logger, fresh: true }),
    ).toBeNull();
    expect(
      loadNativeModule("files", {
        env: { MX_NATIVE: "0" },
        logger,
        fresh: true,
      }),
    ).toBeNull();
  });
});

describe("fallback when the addon cannot load", () => {
  it("returns null and logs once when no addon file exists", () => {
    const logger = vi.fn();
    const state = getNativeState({
      env: {},
      candidates: [join(scratch, "missing.node")],
      logger,
      fresh: true,
    });
    expect(state.addon).toBeNull();
    expect(state.reason).toBe("not-found");
    expect(logger).toHaveBeenCalledTimes(1);
    expectNoCapabilities({ ...state.capabilities });
  });

  it("returns null and logs once when the addon file is broken", async () => {
    const broken = join(scratch, "broken.node");
    await writeFile(broken, "not a shared library");
    const logger = vi.fn();
    const state = getNativeState({
      env: {},
      candidates: [broken],
      logger,
      fresh: true,
    });
    expect(state.addon).toBeNull();
    expect(state.reason).toBe("load-failed");
    expect(state.error).toContain("broken.node");
    expect(logger).toHaveBeenCalledTimes(1);
  });

  it("returns null on a platform without a prebuilt triple", () => {
    const logger = vi.fn();
    const state = getNativeState({
      env: {},
      triple: null,
      logger,
      fresh: true,
    });
    expect(state.reason).toBe("unsupported-platform");
    expect(logger).toHaveBeenCalledTimes(1);
  });

  it("caches the first result unless fresh is set", () => {
    const first = getNativeState();
    expect(getNativeState()).toBe(first);
    expect(getNativeCapabilities()).toBe(first.capabilities);
  });
});

describe("addon location", () => {
  it("maps platforms to napi-style triples", () => {
    expect(resolveNativeTriple("darwin", "arm64")).toBe("darwin-arm64");
    expect(resolveNativeTriple("darwin", "x64")).toBe("darwin-x64");
    expect(resolveNativeTriple("linux", "x64", () => false)).toBe(
      "linux-x64-gnu",
    );
    expect(resolveNativeTriple("linux", "arm64", () => true)).toBe(
      "linux-arm64-musl",
    );
    expect(resolveNativeTriple("win32", "x64")).toBe("win32-x64-msvc");
    expect(resolveNativeTriple("freebsd", "x64")).toBeNull();
    expect(nativeAddonFileName("darwin-arm64")).toBe(
      "mx-bb-native.darwin-arm64.node",
    );
  });

  it("honors MX_NATIVE_PATH and looks in prebuilds/", () => {
    expect(
      nativeAddonCandidates("darwin-arm64", { MX_NATIVE_PATH: "/x/y.node" }),
    ).toEqual(["/x/y.node"]);
    const candidates = nativeAddonCandidates("linux-x64-gnu", {});
    expect(candidates.length).toBeGreaterThan(0);
    for (const candidate of candidates) {
      expect(candidate).toMatch(
        /prebuilds[\\/]mx-bb-native\.linux-x64-gnu\.node$/,
      );
    }
  });

  it("prefers app.asar.unpacked inside a packaged Electron app", () => {
    expect(
      preferUnpackedAsarPath(
        "/A.app/Contents/Resources/app.asar/node_modules/@multiplex/native/prebuilds/x.node",
      ),
    ).toBe(
      "/A.app/Contents/Resources/app.asar.unpacked/node_modules/@multiplex/native/prebuilds/x.node",
    );
    expect(preferUnpackedAsarPath("/r/app.asar.unpacked/x.node")).toBe(
      "/r/app.asar.unpacked/x.node",
    );
    expect(preferUnpackedAsarPath("C:\\r\\app.asar\\x.node")).toBe(
      "C:\\r\\app.asar.unpacked\\x.node",
    );
  });
});
