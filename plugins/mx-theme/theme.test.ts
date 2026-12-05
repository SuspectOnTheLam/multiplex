import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const manifest = JSON.parse(
  readFileSync(new URL("./package.json", import.meta.url), "utf8"),
) as {
  name: string;
  bb: { themes: { id: string; css: string }[] };
};

const themeCss = readFileSync(
  new URL(manifest.bb.themes[0]?.css ?? "", import.meta.url),
  "utf8",
);

type Tokens = ReadonlyMap<string, string>;

function readBlock(css: string, selector: string): Tokens {
  const pattern = new RegExp(
    `(?:^|\\n)${selector
      .split(",")
      .map((part) => part.trim().replace(/[.*+?^${}()|[\]\\]/gu, "\\$&"))
      .join(",\\s*")}\\s*\\{`,
    "u",
  );
  const start = css.search(pattern);
  if (start === -1) throw new Error(`missing ${selector} block`);
  const end = css.indexOf("}", start);
  const body = css.slice(css.indexOf("{", start) + 1, end);
  const tokens = new Map<string, string>();
  for (const declaration of body.split(";")) {
    const trimmed = declaration.trim();
    if (trimmed.length === 0) continue;
    const colon = trimmed.indexOf(":");
    tokens.set(trimmed.slice(0, colon).trim(), trimmed.slice(colon + 1).trim());
  }
  return tokens;
}

function resolve(tokens: Tokens, name: string): string {
  const value = tokens.get(name);
  if (value === undefined) throw new Error(`${name} is not declared`);
  const reference = /^var\((--[\w-]+)\)$/u.exec(value);
  return reference?.[1] === undefined ? value : resolve(tokens, reference[1]);
}

function channels(hex: string): [number, number, number] {
  const match = /^#([0-9a-f]{6})$/iu.exec(hex);
  if (match?.[1] === undefined)
    throw new Error(`${hex} is not a #rrggbb colour`);
  const value = match[1];
  return [0, 2, 4].map((offset) =>
    Number.parseInt(value.slice(offset, offset + 2), 16),
  ) as [number, number, number];
}

function luminance(hex: string): number {
  const [red, green, blue] = channels(hex).map((channel) => {
    const unit = channel / 255;
    return unit <= 0.03928 ? unit / 12.92 : ((unit + 0.055) / 1.055) ** 2.4;
  }) as [number, number, number];
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

function contrast(foreground: string, background: string): number {
  const lighter = Math.max(luminance(foreground), luminance(background));
  const darker = Math.min(luminance(foreground), luminance(background));
  return (lighter + 0.05) / (darker + 0.05);
}

function overlay(base: string, rgba: string): string {
  const match =
    /^rgb\((\d+) (\d+) (\d+) \/ ([\d.]+)\)$/u.exec(rgba) ??
    (() => {
      throw new Error(`${rgba} is not an rgb() overlay`);
    })();
  const alpha = Number(match[4]);
  const over = [match[1], match[2], match[3]].map(Number);
  const mixed = channels(base).map((channel, index) =>
    Math.round(channel * (1 - alpha) + (over[index] ?? 0) * alpha),
  );
  return `#${mixed.map((channel) => channel.toString(16).padStart(2, "0")).join("")}`;
}

function fade(foreground: string, background: string, alpha: number): string {
  const over = channels(foreground);
  const mixed = channels(background).map((channel, index) =>
    Math.round(channel * (1 - alpha) + (over[index] ?? 0) * alpha),
  );
  return `#${mixed.map((channel) => channel.toString(16).padStart(2, "0")).join("")}`;
}

const TEXT_TOKENS = [
  "--foreground",
  "--muted-foreground",
  "--readback-foreground",
  "--subtle-foreground",
  "--timeline-accent",
  "--file-accent",
  "--destructive",
  "--destructive-text",
  "--warning-text",
  "--success-foreground",
  "--diff-added",
  "--diff-removed",
];

const variants = [
  ["light", readBlock(themeCss, ":root, .light")],
  ["dark", readBlock(themeCss, ".dark")],
] as const;

describe("Multiplex theme manifest", () => {
  it("contributes one theme whose id the app's default points at", () => {
    expect(manifest.name).toBe("bb-plugin-mx-theme");
    expect(manifest.bb.themes.map((theme) => theme.id)).toEqual(["multiplex"]);
  });

  it("only declares custom properties, so it needs no app code", () => {
    for (const [, tokens] of variants) {
      for (const name of tokens.keys()) expect(name).toMatch(/^--[\w-]+$/u);
    }
    const rules = themeCss
      .replace(/@media[^{]+\{/gu, "")
      .split("}")
      .map((rule) => rule.trim())
      .filter((rule) => rule.length > 0);
    for (const rule of rules) {
      const body = rule.slice(rule.indexOf("{") + 1);
      for (const declaration of body.split(";")) {
        const name = declaration.trim().split(":")[0] ?? "";
        if (name.length > 0) expect(name.trim()).toMatch(/^--[\w-]+$/u);
      }
    }
  });

  it("uses a shorter top strip only where the pointer is precise", () => {
    expect(themeCss).toMatch(
      /@media \(pointer: fine\) \{\s*:root \{\s*--bb-app-chrome-row-height: 2\.25rem;/u,
    );
  });
});

describe.each(variants)("Multiplex theme (%s)", (_variant, tokens) => {
  const surfaces = {
    canvas: resolve(tokens, "--background"),
    sidebar: resolve(tokens, "--sidebar"),
    card: resolve(tokens, "--card"),
    popover: resolve(tokens, "--popover"),
    sidebarAccent: resolve(tokens, "--sidebar-accent"),
  };
  const selectedRow = overlay(
    surfaces.sidebar,
    resolve(tokens, "--state-active"),
  );

  it.each(TEXT_TOKENS)(
    "keeps %s at WCAG AA (4.5:1) on every surface and on a selected row",
    (token) => {
      const color = resolve(tokens, token);
      for (const surface of [...Object.values(surfaces), selectedRow]) {
        expect(contrast(color, surface)).toBeGreaterThanOrEqual(4.5);
      }
    },
  );

  it("sets secondary and tertiary text clearly apart from body text", () => {
    const body = contrast(resolve(tokens, "--foreground"), surfaces.canvas);
    const secondary = contrast(
      resolve(tokens, "--muted-foreground"),
      surfaces.canvas,
    );
    const tertiary = contrast(
      resolve(tokens, "--subtle-foreground"),
      surfaces.canvas,
    );
    expect(secondary).toBeLessThan(body * 0.6);
    expect(tertiary).toBeLessThan(secondary);
  });

  it("keeps body text between 12:1 and 15:1 on the canvas", () => {
    const ratio = contrast(resolve(tokens, "--foreground"), surfaces.canvas);
    expect(ratio).toBeGreaterThanOrEqual(12);
    expect(ratio).toBeLessThanOrEqual(15);
  });

  it("paints ink primary buttons with readable labels", () => {
    expect(
      contrast(
        resolve(tokens, "--primary-foreground"),
        resolve(tokens, "--primary"),
      ),
    ).toBeGreaterThanOrEqual(4.5);
    expect(
      contrast(
        resolve(tokens, "--background"),
        resolve(tokens, "--foreground"),
      ),
    ).toBeGreaterThanOrEqual(4.5);
  });

  it("keeps labels on destructive and attention fills readable", () => {
    expect(
      contrast(
        resolve(tokens, "--destructive-foreground"),
        resolve(tokens, "--destructive"),
      ),
    ).toBeGreaterThanOrEqual(4.5);
    expect(
      contrast(
        resolve(tokens, "--attention-foreground"),
        resolve(tokens, "--attention"),
      ),
    ).toBeGreaterThanOrEqual(4.5);
  });

  it("gives control outlines and the focus ring 3:1 against the page (WCAG 1.4.11)", () => {
    for (const token of ["--input", "--ring"]) {
      for (const surface of Object.values(surfaces)) {
        expect(
          contrast(resolve(tokens, token), surface),
        ).toBeGreaterThanOrEqual(3);
      }
    }
  });

  it("sets the app's Multiplex hooks so faded labels and transcript links stay at AA", () => {
    expect(resolve(tokens, "--mx-markdown-link")).toBe(
      resolve(tokens, "--timeline-accent"),
    );
    expect(resolve(tokens, "--mx-strip-hairline")).toBe(
      resolve(tokens, "--border-hairline"),
    );
    expect(tokens.get("--mx-home-strip")).toBe("var(--surface-scrim)");
    expect(tokens.get("--mx-faded-text-opacity")).toBe("100%");
    const pastRowOpacity = Number(tokens.get("--mx-past-row-opacity"));
    expect(pastRowOpacity).toBeLessThan(1);
    for (const token of ["--foreground", "--muted-foreground"]) {
      for (const surface of [surfaces.canvas, surfaces.sidebar]) {
        expect(
          contrast(
            fade(resolve(tokens, token), surface, pastRowOpacity),
            surface,
          ),
        ).toBeGreaterThanOrEqual(4.5);
      }
    }
  });

  it("keeps the shell neutral: hairlines stay quieter than control outlines", () => {
    const canvas = surfaces.canvas;
    expect(contrast(resolve(tokens, "--border"), canvas)).toBeLessThan(
      contrast(resolve(tokens, "--input"), canvas),
    );
    expect(contrast(resolve(tokens, "--border"), canvas)).toBeLessThan(1.5);
  });
});
