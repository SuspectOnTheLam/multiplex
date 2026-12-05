import { BRAND } from "@bb/config/brand";

export const DESKTOP_BRAND = {
  productName: BRAND.productName,
  appId: BRAND.appId,
  executableName: BRAND.cliName,
  devApplicationName: `${BRAND.cliName}-dev`,
  urlScheme: BRAND.urlScheme,
  userDataDirName: `${BRAND.productName} Desktop`,
  websiteUrl: BRAND.websiteUrl,
  licenseUrl: `${BRAND.repositoryUrl}/blob/HEAD/LICENSE`,
  uninstallUrl: `${BRAND.docsUrl}/#uninstall`,
} as const;

export { desktopUpdateReleaseBaseUrl } from "@bb/config/brand";

export type DesktopBrandChannel = "latest" | "nightly";

export function desktopApplicationName(channel: DesktopBrandChannel): string {
  return channel === "nightly"
    ? `${DESKTOP_BRAND.productName} Nightly`
    : DESKTOP_BRAND.productName;
}

export function desktopAppId(channel: DesktopBrandChannel): string {
  return channel === "nightly"
    ? `${DESKTOP_BRAND.appId}.nightly`
    : DESKTOP_BRAND.appId;
}

export function desktopUserDataDirName(args: {
  channel: DesktopBrandChannel;
  isPackaged: boolean;
}): string {
  if (!args.isPackaged) {
    return DESKTOP_BRAND.devApplicationName;
  }
  return args.channel === "nightly"
    ? `${DESKTOP_BRAND.userDataDirName} Nightly`
    : DESKTOP_BRAND.userDataDirName;
}

export function isDesktopBrandUrl(value: string): boolean {
  try {
    return new URL(value).protocol === `${DESKTOP_BRAND.urlScheme}:`;
  } catch {
    return false;
  }
}
