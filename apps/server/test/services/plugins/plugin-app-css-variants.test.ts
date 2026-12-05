import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { describe, expect, it } from "vitest";
import {
  dropAnonymousPluginRootScope,
  dropHostProvidedTailwind,
  keyPluginScopeOnAttribute,
} from "@bb/plugin-build";
import {
  readPluginCssVariant,
  type PluginCssScope,
} from "../../../src/services/plugins/app-bundle.js";

const SCOPES: PluginCssScope[] = ["legacy", "owned-root", "plugin-attribute"];

const SYNTHETIC_CSS = [
  "@layer theme,base,components,utilities;",
  "@layer theme{:root,:host{--color-red-500:oklch(63.7% .237 25.331)}}",
  "@layer utilities{:where([data-bb-plugin=demo]),[data-bb-plugin-root]:not([data-bb-plugin]){& .line-clamp-2{-webkit-line-clamp:2}}}",
  ":where([data-bb-plugin=demo]) .flex,[data-bb-plugin-root]:not([data-bb-plugin]) .flex{display:flex}",
  '@property --tw-shadow{syntax:"*";inherits:false;initial-value:0 0 #0000}',
].join("\n");

function eagerVariant(
  original: string,
  ownsEveryRoot: boolean,
  scope: PluginCssScope,
  hostTailwind: boolean,
): string {
  const css = {
    original,
    withoutHostTailwind: dropHostProvidedTailwind(original),
  };
  const transform = (fn: (value: string) => string) => ({
    original: fn(css.original),
    withoutHostTailwind: fn(css.withoutHostTailwind),
  });
  const ownedRootCss = ownsEveryRoot
    ? transform(dropAnonymousPluginRootScope)
    : null;
  const pluginAttributeCss = ownsEveryRoot
    ? transform(keyPluginScopeOnAttribute)
    : null;
  const ownedRoot = ownedRootCss ?? css;
  const selected =
    scope === "plugin-attribute"
      ? (pluginAttributeCss ?? ownedRoot)
      : scope === "owned-root"
        ? ownedRoot
        : css;
  return hostTailwind ? selected.withoutHostTailwind : selected.original;
}

function builtPluginCss(): { name: string; css: string }[] {
  const pluginsDir = resolve(__dirname, "../../../../../plugins");
  if (!existsSync(pluginsDir)) return [];
  return readdirSync(pluginsDir)
    .map((name) => ({ name, path: join(pluginsDir, name, "dist", "app.css") }))
    .filter((entry) => existsSync(entry.path))
    .map((entry) => ({
      name: entry.name,
      css: readFileSync(entry.path, "utf8"),
    }));
}

function expectSameAsEager(original: string): void {
  for (const ownsEveryRoot of [true, false]) {
    const source = {
      original: Buffer.from(original),
      ownsEveryRoot,
      variants: new Map<string, Buffer>(),
    };
    for (const scope of SCOPES) {
      for (const hostTailwind of [false, true]) {
        const lazy = readPluginCssVariant(source, { hostTailwind, scope });
        expect(lazy.toString("utf8")).toBe(
          eagerVariant(original, ownsEveryRoot, scope, hostTailwind),
        );
        expect(readPluginCssVariant(source, { hostTailwind, scope })).toBe(
          lazy,
        );
      }
    }
  }
}

describe("lazy plugin CSS variants", () => {
  it("match the eager variants for a synthetic plugin stylesheet", () => {
    expectSameAsEager(SYNTHETIC_CSS);
  });

  it("match the eager variants for every built first-party plugin stylesheet", () => {
    for (const { css } of builtPluginCss()) {
      expectSameAsEager(css);
    }
  });

  it("serves the original bytes untouched when no transform applies", () => {
    const original = Buffer.from(SYNTHETIC_CSS);
    const source = {
      original,
      ownsEveryRoot: false,
      variants: new Map<string, Buffer>(),
    };
    for (const scope of SCOPES) {
      expect(readPluginCssVariant(source, { hostTailwind: false, scope })).toBe(
        original,
      );
    }
  });

  it("computes only the variants that are requested", () => {
    const source = {
      original: Buffer.from(SYNTHETIC_CSS),
      ownsEveryRoot: true,
      variants: new Map<string, Buffer>(),
    };
    readPluginCssVariant(source, {
      hostTailwind: true,
      scope: "plugin-attribute",
    });
    expect([...source.variants.keys()]).toEqual(["plugin-attribute:host"]);
  });
});
