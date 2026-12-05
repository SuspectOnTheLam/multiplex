import { readFileSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { parseMarketplaceManifest } from "../../../src/services/plugin-catalog/marketplace-manifest.js";
import { BUNDLED_MULTIPLEX_MARKETPLACE } from "../../../src/services/plugin-catalog/multiplex-marketplace.js";
import {
  BB_OFFICIAL_BUNDLED_PLUGINS,
  MULTIPLEX_PLUGINS,
} from "../../../src/services/plugins/builtin-registry.js";

const repositoryRoot = join(import.meta.dirname, "../../../../..");

function readJson(relativePath: string): unknown {
  return JSON.parse(readFileSync(join(repositoryRoot, relativePath), "utf8"));
}

describe("multiplex-official catalog", () => {
  it("matches the snapshot the Worker serves", () => {
    expect(readJson("cloud/catalog/multiplex-official.json")).toEqual(
      BUNDLED_MULTIPLEX_MARKETPLACE,
    );
  });

  it("parses as a fetched catalog (git sources, no bundled sources)", () => {
    expect(() =>
      parseMarketplaceManifest(
        BUNDLED_MULTIPLEX_MARKETPLACE,
        "multiplex-official",
      ),
    ).not.toThrow();
  });

  it("lists every bundled Multiplex plugin from the install-ready plugins-dist branch", () => {
    const entries = new Map(
      BUNDLED_MULTIPLEX_MARKETPLACE.plugins.map((entry) => [entry.id, entry]),
    );
    for (const plugin of MULTIPLEX_PLUGINS) {
      const entry = entries.get(plugin.pluginId);
      expect(entry?.source).toEqual({
        git: {
          url: "https://github.com/SuspectOnTheLam/multiplex.git",
          subdir: `plugins/${plugin.name}`,
          ref: "plugins-dist",
        },
      });
      const manifest = readJson(`plugins/${plugin.name}/package.json`) as {
        bb: { name: string; description: string };
      };
      expect(entry?.displayName).toBe(manifest.bb.name);
      expect(entry?.description).toBe(manifest.bb.description);
    }
  });

  it("keeps Multiplex plugins out of the bb-official catalog", () => {
    const bbOfficial = new Set(
      BB_OFFICIAL_BUNDLED_PLUGINS.map((plugin) => plugin.pluginId),
    );
    for (const plugin of MULTIPLEX_PLUGINS) {
      expect(plugin.pluginId).toMatch(/^mx-/u);
      expect(bbOfficial.has(plugin.pluginId)).toBe(false);
    }
  });
});
