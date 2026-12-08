const API_BASE_URL = "https://api.multiplex.build";
const WEBSITE_URL = "https://multiplex.build";

export const BRAND = {
  productName: "Multiplex",
  cliName: "multiplex",
  cliAliasName: "bb",
  npmPackageName: "multiplex-app",
  appId: "build.multiplex.desktop",
  urlScheme: "multiplex",
  dataDirName: ".multiplex",
  devDataRootDir: ".multiplex-dev",
  ports: {
    server: 38986,
    hostDaemon: 38987,
  },
  apiBaseUrl: API_BASE_URL,
  telemetryUrl: `${API_BASE_URL}/api/telemetry/v1/batch`,
  desktopUpdateFeedBaseUrl: `${API_BASE_URL}/api/desktop/v1`,
  websiteUrl: WEBSITE_URL,
  docsUrl: `${WEBSITE_URL}/docs`,
  repositoryUrl: "https://github.com/SuspectOnTheLam/multiplex",
  defaultThemeId: "plugin:mx-theme:multiplex",
  bundledPluginIds: [
    "mx-theme",
    "mx-workspace",
    "mx-checkpoints",
    "mx-files",
    "mx-linear",
  ],
  layout: {
    sidebarDefaultWidth: 260,
    sidePanelDefaultWidthPercent: 32,
  },
  upstream: {
    productName: "bb",
    cliName: "bb",
    npmPackageName: "bb-app",
    dataDirName: ".bb",
    ports: {
      server: 38886,
      hostDaemon: 38887,
    },
    repositoryUrl: "https://github.com/get-bb/bb",
  },
} as const;

export type Brand = typeof BRAND;

export function desktopUpdateReleaseBaseUrl(releaseTag: string): string {
  return `${BRAND.desktopUpdateFeedBaseUrl}/releases/download/${encodeURIComponent(releaseTag)}/`;
}
