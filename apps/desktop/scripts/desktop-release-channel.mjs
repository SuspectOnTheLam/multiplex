const DESKTOP_RELEASE_CHANNEL_ENV_NAME = "BB_DESKTOP_RELEASE_CHANNEL";

export function resolveDesktopReleaseChannel(env) {
  const rawChannel = env[DESKTOP_RELEASE_CHANNEL_ENV_NAME]?.trim();
  if (rawChannel === undefined || rawChannel.length === 0) {
    return "latest";
  }
  if (rawChannel === "latest" || rawChannel === "nightly") {
    return rawChannel;
  }

  throw new Error(
    `${DESKTOP_RELEASE_CHANNEL_ENV_NAME} must be latest or nightly, got ${rawChannel}.`,
  );
}

export function resolveDesktopBuildPlatform(nodePlatform) {
  if (nodePlatform === "darwin") {
    return "macos";
  }
  if (nodePlatform === "linux") {
    return "linux";
  }
  if (nodePlatform === "win32") {
    return "windows";
  }

  throw new Error(
    `Desktop builds support darwin, linux, and win32 only, got ${nodePlatform}.`,
  );
}

const DESKTOP_APP_ID = "build.multiplex.desktop";
const DESKTOP_PRODUCT_NAME = "Multiplex";
const DESKTOP_EXECUTABLE_NAME = "multiplex";
const DESKTOP_UPDATE_FEED_BASE_URL =
  "https://api.multiplex.build/api/desktop/v1/releases/download/";

export function createDesktopReleaseConfig(channel) {
  if (channel === "nightly") {
    return {
      appId: `${DESKTOP_APP_ID}.nightly`,
      applicationName: `${DESKTOP_PRODUCT_NAME} Nightly`,
      artifactName: `${DESKTOP_EXECUTABLE_NAME}-nightly-\${version}-\${arch}.\${ext}`,
      iconFileName: "icon-nightly.png",
      // The Linux binary name must differ from stable so both channels can be
      // installed at once without one shadowing the other on PATH.
      linuxExecutableName: `${DESKTOP_EXECUTABLE_NAME}-nightly`,
      macIconPath: "assets/icon-nightly.icns",
      releaseTag: "desktop-nightly",
      windowsInstallName: `${DESKTOP_EXECUTABLE_NAME}-nightly`,
      updateMetadataFileNames: {
        linux: "nightly-linux.yml",
        macos: "nightly-mac.yml",
        windows: "nightly.yml",
      },
    };
  }

  return {
    appId: DESKTOP_APP_ID,
    applicationName: DESKTOP_PRODUCT_NAME,
    artifactName: "${productName}-${version}-${arch}.${ext}",
    iconFileName: "icon.png",
    linuxExecutableName: DESKTOP_EXECUTABLE_NAME,
    macIconPath: "assets/icon.icns",
    releaseTag: "desktop-latest",
    windowsInstallName: DESKTOP_EXECUTABLE_NAME,
    updateMetadataFileNames: {
      linux: "latest-linux.yml",
      macos: "latest-mac.yml",
      windows: "latest.yml",
    },
  };
}

export function createDesktopUpdateReleaseBaseUrl(releaseTag) {
  return `${DESKTOP_UPDATE_FEED_BASE_URL}${releaseTag}/`;
}
