import { BRAND } from "@bb/config/brand";
import type { MarketplaceManifestV2 } from "./marketplace-manifest.js";

export const MULTIPLEX_MARKETPLACE_NAME = "multiplex-official";

export const MULTIPLEX_MARKETPLACE_URL = `${BRAND.apiBaseUrl}/marketplace/v2/${MULTIPLEX_MARKETPLACE_NAME}.json`;

const MULTIPLEX_PLUGIN_AUTHOR = {
  name: BRAND.productName,
  url: BRAND.websiteUrl,
};

function multiplexRepositorySource(pluginDirectory: string) {
  return {
    git: {
      url: `${BRAND.repositoryUrl}.git`,
      subdir: `plugins/${pluginDirectory}`,
      ref: "plugins-dist",
    },
  };
}

export const MULTIPLEX_CATALOG_ENTRIES: MarketplaceManifestV2["plugins"] = [
  {
    id: "mx-theme",
    displayName: `${BRAND.productName} theme`,
    description: `${BRAND.productName}'s default colours: soft brown-grey surfaces, dark text-coloured buttons and thin dividers, in light and dark.`,
    icon: "Palette",
    category: "themes-and-appearance",
    tags: ["theme"],
    author: MULTIPLEX_PLUGIN_AUTHOR,
    source: multiplexRepositorySource("mx-theme"),
  },
  {
    id: "mx-workspace",
    displayName: "Workspaces",
    description:
      "Projects and their workspaces in the sidebar, one row per worktree with its status, branch, pull request and line changes; chat tabs, Run, and a workspace inspector with changes, run output, setup and ports.",
    icon: "FolderGit",
    category: "thread-management",
    tags: ["layout", "sidebar", "worktrees"],
    author: MULTIPLEX_PLUGIN_AUTHOR,
    source: multiplexRepositorySource("mx-workspace"),
  },
  {
    id: "mx-checkpoints",
    displayName: "Checkpoints",
    description:
      "Per-turn file checkpoints for every chat: see what each turn changed, roll a workspace back to any turn, and fork a new workspace from a checkpoint.",
    icon: "RotateCcw",
    category: "code-and-reviews",
    tags: ["checkpoints", "rollback", "git"],
    author: MULTIPLEX_PLUGIN_AUTHOR,
    source: multiplexRepositorySource("mx-checkpoints"),
  },
  {
    id: "mx-files",
    displayName: "Files",
    description:
      "Search file contents across a workspace, browse every file in a tree, and see the artifacts agents produced.",
    icon: "Search",
    category: "file-viewers-and-editors",
    tags: ["search", "files", "artifacts"],
    author: MULTIPLEX_PLUGIN_AUTHOR,
    source: multiplexRepositorySource("mx-files"),
  },
  {
    id: "mx-linear",
    displayName: "Linear",
    description: `Linear issues in ${BRAND.productName} with a personal API key: browse and search your issues, mention them in chats, start a workspace from one, and link its pull request back.`,
    icon: "ListTodo",
    category: "tasks-and-workflows",
    tags: ["linear", "issues"],
    author: MULTIPLEX_PLUGIN_AUTHOR,
    source: multiplexRepositorySource("mx-linear"),
  },
];

export const BUNDLED_MULTIPLEX_MARKETPLACE: MarketplaceManifestV2 = {
  schemaVersion: 2,
  name: MULTIPLEX_MARKETPLACE_NAME,
  displayName: `${BRAND.productName} Official`,
  description: `Plugins published by the ${BRAND.productName} team.`,
  plugins: MULTIPLEX_CATALOG_ENTRIES,
};
