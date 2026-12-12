import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tokenClass } from "../files/syntaxHighlight";
import { ACCENTS } from "./accents";
import { TEXT_MIN } from "./color/guard";
import {
  ANSI_KEYS,
  CODE_TINT_BUDGET,
  SHIPPED_BASE_HEX,
  SHIPPED_CONTRAST,
  buildCodeBackgrounds,
  deriveTokens,
  type TokenKey,
} from "./color/derive";
import { contrastRatio, formatHex, inSrgbGamut, oklchToRgb, type Rgb } from "./color/oklch";

const css = readFileSync(new URL("../../app.css", import.meta.url), "utf8");
const lightCss = css.match(/html\.light\s*\{([\s\S]*?)\n\}/)?.[1] ?? "";

function rgbVariable(name: string): [number, number, number] {
  const match = lightCss.match(new RegExp(`--${name}:\\s*(\\d+)\\s+(\\d+)\\s+(\\d+)`));
  if (!match) throw new Error(`missing --${name}`);
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

function luminance(rgb: readonly number[]): number {
  const [r, g, b] = rgb.map((channel) => {
    const value = channel / 255;
    return value <= 0.03928 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

function contrast(foreground: readonly number[], background: readonly number[]): number {
  const a = luminance(foreground);
  const b = luminance(background);
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

function composite(foreground: readonly number[], background: readonly number[], alpha: number) {
  return foreground.map((channel, index) =>
    Math.round(channel * alpha + background[index] * (1 - alpha)),
  );
}

describe("light-theme contrast contract", () => {
  const lightHover: [number, number, number] = [236, 238, 248];

  it("keeps ordinary text and accent text above WCAG AA on the darkest light surface", () => {
    expect(contrast(rgbVariable("c-text-muted"), lightHover)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(rgbVariable("c-accent"), lightHover)).toBeGreaterThanOrEqual(4.5);
  });

  it("keeps 80%-opacity control borders distinguishable at 3:1", () => {
    const rendered = composite(rgbVariable("c-border"), lightHover, 0.8);
    expect(contrast(rendered, lightHover)).toBeGreaterThanOrEqual(3);
  });

  it("has no light-only status ramp: status colour is the --c-ok/warn/danger/info roles, measured in both themes below", () => {
    expect(css).not.toMatch(/--c-status-/);
  });

  it("has no class-attribute remap of text colour, so a theme is only ever the tokens", () => {
    expect(css).not.toMatch(/\[class~=["']text-/);
  });

  it("emits no translucent muted or accent text, which the light theme used to patch up with a remap", () => {
    // `text-textMuted/60` is the muted colour at 60% alpha: below 4.5:1 on a
    // light surface by construction. Text that wants to be quieter than
    // muted uses `text-faint`, which is opaque and held to 4.5:1 below.
    const offenders: string[] = [];
    const walk = (dir: URL) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const child = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
        if (entry.isDirectory()) walk(child);
        else if (/\.(svelte|ts)$/.test(entry.name) && !/\.test\.ts$/.test(entry.name)) {
          const text = readFileSync(child, "utf8");
          const hit = text.match(/(?<![\w\-/[])(?:placeholder:)?text-(?:textMuted\/(?:40|50|60|70|80)|accent\/(?:60|70|80))(?![\w/])/);
          if (hit) offenders.push(`${entry.name}: ${hit[0]}`);
        }
      }
    };
    walk(new URL("../../", import.meta.url));
    expect(offenders).toEqual([]);
  });
});

/**
 * The foundation roles (design language §4.1) held to the §4.3 guard, read from
 * the stylesheet that ships so a hand edit of a triplet is caught, and compared
 * with deriveTokens() so the CSS and the derivation cannot drift apart.
 */
describe("foundation color roles meet the contrast guard in both themes", () => {
  const darkStart = css.indexOf("html.dark {");
  const darkCss = css.slice(darkStart, css.indexOf("\n  }", darkStart));
  const blocks = { dark: darkCss, light: lightCss } as const;
  const ROLES = ["ok", "warn", "danger", "info", "unknown"] as const;

  function triplet(theme: "dark" | "light", name: string): Rgb {
    const match = blocks[theme].match(new RegExp(`--${name}:\\s*(\\d+)\\s+(\\d+)\\s+(\\d+)`));
    if (!match) throw new Error(`missing --${name} in the ${theme} theme`);
    return [Number(match[1]), Number(match[2]), Number(match[3])];
  }

  /** Straight-alpha composite, unrounded: the browser does not round it either. */
  function over(foreground: Rgb, background: Rgb, alpha: number): Rgb {
    return [
      foreground[0] * alpha + background[0] * (1 - alpha),
      foreground[1] * alpha + background[1] * (1 - alpha),
      foreground[2] * alpha + background[2] * (1 - alpha),
    ];
  }

  it("finds the dark block it is meant to be checking", () => {
    expect(darkStart).toBeGreaterThan(0);
    expect(darkCss).toContain("--c-bg:");
    expect(darkCss).toContain("--c-ok:");
  });

  describe.each(["dark", "light"] as const)("%s theme", (theme) => {
    const surfaces = ["c-bg", "c-surface", "c-surface-hover"].map((name) => triplet(theme, name));

    it.each([...ROLES, "accent"])("keeps %s text at 4.5:1 on every surface", (role) => {
      for (const surface of surfaces) {
        expect(contrastRatio(triplet(theme, `c-${role}`), surface)).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });

    it("keeps faint text at 4.5:1 on every surface", () => {
      for (const surface of surfaces) {
        expect(contrastRatio(triplet(theme, "c-text-faint"), surface)).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });

    it.each([...ROLES, "accent"])("keeps the ink on a %s fill at 4.5:1", (role) => {
      expect(contrastRatio(triplet(theme, `c-on-${role}`), triplet(theme, `c-${role}`))).toBeGreaterThanOrEqual(TEXT_MIN);
    });

    it.each(ROLES)("keeps %s text readable on its own 10% chip tint over every surface", (role) => {
      // 10% is the strongest tint that holds 4.5:1 for every role in both
      // themes (measured worst case 4.57); 15% dropped light `ok` to 4.30.
      const color = triplet(theme, `c-${role}`);
      for (const surface of surfaces) {
        expect(contrastRatio(color, over(color, surface, 0.1))).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });

    it("paints every gp-chip and icon-button tint at the 10% this test measures", () => {
      const chip = css.slice(css.indexOf("@utility gp-chip"), css.indexOf("@utility gp-floor"));
      const iconButton = css.slice(css.indexOf("@utility gp-icon-btn"), css.indexOf("@utility gp-pill"));
      const tints = [...(chip + iconButton).matchAll(/background-color: rgb\(var\(--c-[a-z]+\) \/ ([\d.]+)\)/g)].map(
        (match) => match[1],
      );
      expect(tints.length).toBeGreaterThanOrEqual(7);
      expect([...new Set(tints)]).toEqual(["0.1"]);
    });

    it("paints the selected row at the 12% this test measures", () => {
      const row = css.slice(css.indexOf("@utility gp-row"), css.indexOf("@utility gp-label"));
      expect(row).toMatch(/\[data-selected="true"\]\s*\{\s*background-color: rgb\(var\(--c-accent\) \/ 0\.12\)/);
    });

    it("keeps accent text readable on a selected row's 12% accent tint over every surface", () => {
      const accent = triplet(theme, "c-accent");
      for (const surface of surfaces) {
        expect(contrastRatio(accent, over(accent, surface, 0.12))).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });

    describe("syntax roles", () => {
      // The code background (viewer pane, panels it can sit in) plus every tint
      // layer the diff and code viewers paint under syntax-coloured tokens:
      // diff rows, hovered diff rows, stacked word-diff highlights, non-active
      // search matches (alone and over diff/hovered rows), and selected lines.
      const codeBackgrounds: Rgb[] = buildCodeBackgrounds(surfaces, {
        ok: triplet(theme, "c-ok"),
        danger: triplet(theme, "c-danger"),
        warn: triplet(theme, "c-warn"),
        accent: triplet(theme, "c-accent"),
      });

      function syntaxColour(name: string): Rgb {
        const match = blocks[theme].match(
          new RegExp(`--c-syntax-${name}:\\s*oklch\\(([\\d.]+)\\s+([\\d.]+)\\s+([\\d.]+)\\)`),
        );
        if (!match) throw new Error(`missing --c-syntax-${name} (as oklch) in the ${theme} theme`);
        const lch = { l: Number(match[1]), c: Number(match[2]), h: Number(match[3]) };
        // The measurement only describes what a browser paints if the colour
        // needs no gamut mapping, so a token is held inside sRGB.
        expect(inSrgbGamut(lch), `--c-syntax-${name} must be inside sRGB`).toBe(true);
        return oklchToRgb(lch);
      }

      const names = [
        "keyword", "type", "string", "number", "function", "operator", "attribute", "property", "regex", "variable",
        "punctuation",
      ];

      it("defines every syntax role in the theme, and a Tailwind colour for each", () => {
        expect(names).toHaveLength(11);
        for (const name of names) {
          expect(blocks[theme], name).toContain(`--c-syntax-${name}:`);
          expect(css, name).toContain(`--color-syntax-${name}: var(--c-syntax-${name});`);
        }
      });

      it.each(names)(
        "keeps %s at 4.5:1 on code surfaces, diff rows, hover rows, stacked word-diffs, search matches, and selected lines",
        (name) => {
          const colour = syntaxColour(name);
          for (const bg of codeBackgrounds) {
            expect(contrastRatio(colour, bg), `${name} on rgb(${bg.map(Math.round).join(" ")})`).toBeGreaterThanOrEqual(TEXT_MIN);
          }
        },
      );

      it("pins DiffViewer and CodeViewer tint classes to CODE_TINT_BUDGET so they cannot drift past 4.5:1", () => {
        const diffViewer = readFileSync(new URL("../components/DiffViewer.svelte", import.meta.url), "utf8");
        const codeViewer = readFileSync(new URL("../components/files/CodeViewer.svelte", import.meta.url), "utf8");
        const pct = (alpha: number) => Math.round(alpha * 100);
        const rowPct = pct(CODE_TINT_BUDGET.diffRow);
        const hoverPct = pct(CODE_TINT_BUDGET.diffRowHover);
        const wordPct = pct(CODE_TINT_BUDGET.wordDiff);
        const searchPct = pct(CODE_TINT_BUDGET.searchMatch);

        // DiffViewer row rest, hover, word-diff, and non-active search match classes.
        expect(diffViewer).toContain(`"bg-ok/${rowPct}"`);
        expect(diffViewer).toContain(`"bg-danger/${rowPct}"`);
        expect(diffViewer).toContain(`hover:bg-ok/${hoverPct}`);
        expect(diffViewer).toContain(`hover:bg-danger/${hoverPct}`);
        expect(diffViewer).toContain(`bg-ok/${wordPct} ring-1 ring-inset ring-ok/50 font-semibold`);
        expect(diffViewer).toContain(`bg-danger/${wordPct} ring-1 ring-inset ring-danger/50 font-semibold`);
        expect(diffViewer).toContain(`bg-warn/${searchPct} ring-1 ring-inset ring-warn/55`);
        // Legacy over-budget classes must not return.
        expect(diffViewer).not.toContain("bg-ok/35");
        expect(diffViewer).not.toContain("bg-danger/35");
        expect(diffViewer).not.toContain("hover:bg-ok/25");
        expect(diffViewer).not.toContain("hover:bg-danger/25");
        expect(diffViewer).not.toContain("bg-warn/30");

        // CodeViewer non-active search match class.
        expect(codeViewer).toContain(`bg-warn/${searchPct} ring-1 ring-inset ring-warn/55`);
        expect(codeViewer).not.toContain("bg-warn/30");
      });

      it("resolves every colour class tokenClass returns to a defined role", () => {
        const types = [
          "keyword", "type", "string", "comment", "number", "function", "operator", "tag", "attribute",
          "property", "punctuation", "regex", "variable", "text",
        ] as const;
        for (const type of types) {
          const colour = tokenClass(type).split(/\s+/).find((token) => token.startsWith("text-"));
          const role = colour?.match(/^text-syntax-([a-z]+)$/)?.[1];
          if (role) expect(names, `${type} -> ${colour}`).toContain(role);
          else expect(colour, type).toMatch(/^text-(faint|textPrimary\/90)$/);
        }
      });
    });

    describe("terminal ANSI 16 roles", () => {
      const terminalSurfaces = ["c-bg", "c-surface"].map((name) => triplet(theme, name));

      function resolveCssColor(varName: string): Rgb {
        const match = blocks[theme].match(new RegExp(`${varName}:\\s*([^;]+);`));
        if (!match) throw new Error(`missing ${varName} in the ${theme} theme`);
        const raw = match[1].trim();
        const rgbVar = raw.match(/^rgb\(var\(--([a-z-]+)\)\)$/);
        if (rgbVar) return triplet(theme, rgbVar[1]);
        const plainVar = raw.match(/^var\(--c-syntax-([a-z]+)\)$/);
        if (plainVar) {
          const syn = blocks[theme].match(
            new RegExp(`--c-syntax-${plainVar[1]}:\\s*oklch\\(([\\d.]+)\\s+([\\d.]+)\\s+([\\d.]+)\\)`),
          );
          if (!syn) throw new Error(`missing --c-syntax-${plainVar[1]} in ${theme}`);
          return oklchToRgb({ l: Number(syn[1]), c: Number(syn[2]), h: Number(syn[3]) });
        }
        const rgbLit = raw.match(/^rgb\((\d+)\s+(\d+)\s+(\d+)\)$/);
        if (rgbLit) return [Number(rgbLit[1]), Number(rgbLit[2]), Number(rgbLit[3])];
        throw new Error(`unrecognised ANSI declaration for ${varName}: ${raw}`);
      }

      it("does not map --gp-ansi-black to --c-surface", () => {
        expect(blocks[theme]).not.toMatch(/--gp-ansi-black:\s*rgb\(var\(--c-surface\)\)/);
      });

      it.each(ANSI_KEYS)("keeps %s at 4.5:1 against terminal grounds (--c-bg and --c-surface)", (ansiVar) => {
        const colour = resolveCssColor(ansiVar);
        for (const surface of terminalSurfaces) {
          expect(
            contrastRatio(colour, surface),
            `${ansiVar} (${theme}) on rgb(${surface.join(" ")})`,
          ).toBeGreaterThanOrEqual(TEXT_MIN);
        }
      });
    });

    it("keeps the default on-accent ink readable on every preset accent, so a preset needs no ink of its own", () => {
      const ink = triplet(theme, "c-on-accent");
      for (const preset of ACCENTS) {
        expect(contrastRatio(ink, preset.rgb[theme]), `${preset.id} (${theme})`).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });

    it("is what deriveTokens produces for the shipped base (the CSS has not drifted from the derivation)", () => {
      const result = deriveTokens(
        { base: SHIPPED_BASE_HEX[theme], accent: formatHex(triplet(theme, "c-accent")), contrast: SHIPPED_CONTRAST },
        theme,
      );
      expect(result.ok).toBe(true);
      if (!result.ok) return;
      const names = ["c-text-faint", "c-on-accent", ...ROLES.flatMap((role) => [`c-${role}`, `c-on-${role}`])];
      for (const name of names) {
        // The key is built from a name this test wrote, so a typo fails as undefined.
        expect(triplet(theme, name).join(" "), `--${name}`).toBe(result.tokens[`--${name}` as TokenKey]);
      }
    });
  });
});
