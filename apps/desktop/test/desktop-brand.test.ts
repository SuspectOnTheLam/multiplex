import { BRAND } from "@bb/config/brand";
import { describe, expect, it } from "vitest";
import {
  createDesktopReleaseConfig,
  createDesktopUpdateReleaseBaseUrl,
} from "../scripts/desktop-release-channel.mjs";
import {
  DESKTOP_BRAND,
  desktopUserDataDirName,
  isDesktopBrandUrl,
} from "../src/desktop-brand.js";
import { createDesktopReleaseInfo } from "../src/desktop-update-provider.js";

describe("desktop brand", () => {
  it("keeps the build script ids in sync with the brand module", () => {
    for (const channel of ["latest", "nightly"] as const) {
      const build = createDesktopReleaseConfig(channel);
      const runtime = createDesktopReleaseInfo(channel);
      expect(build.appId).toBe(runtime.appId);
      expect(build.applicationName).toBe(runtime.applicationName);
      expect(createDesktopUpdateReleaseBaseUrl(build.releaseTag)).toBe(
        runtime.updateReleaseBaseUrl,
      );
    }
    expect(createDesktopReleaseConfig("latest")).toMatchObject({
      appId: BRAND.appId,
      applicationName: BRAND.productName,
      linuxExecutableName: BRAND.cliName,
      windowsInstallName: BRAND.cliName,
    });
  });

  it("never shares stock bb's or the retired native app's identity", () => {
    expect(DESKTOP_BRAND.appId).not.toMatch(/^dev\.bb\./u);
    for (const channel of ["latest", "nightly"] as const) {
      for (const isPackaged of [true, false]) {
        const dir = desktopUserDataDirName({ channel, isPackaged });
        expect(["bb", "bb Nightly", "bb-dev", "Multiplex"]).not.toContain(dir);
      }
    }
  });

  it("recognizes only its own URL scheme", () => {
    expect(isDesktopBrandUrl(`${BRAND.urlScheme}://open`)).toBe(true);
    expect(isDesktopBrandUrl("bb://open")).toBe(false);
    expect(isDesktopBrandUrl("not a url")).toBe(false);
  });
});
