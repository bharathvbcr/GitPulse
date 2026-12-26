// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tokenClass } from "../files/syntaxHighlight";
import { TAB_COLORS, TAB_COLOR_INK, TAB_COLOR_ON_INK } from "../repos/tabColors";
import { ACCENTS } from "./accents";
import { TEXT_MIN } from "./color/guard";
import {
  MUTED_ACCENT_TINT_ALPHA,
  MUTED_WARN_TINT_ALPHA,
  SHIPPED_BASE_HEX,
  SHIPPED_CONTRAST,
  deriveTokens,
  type TokenKey,
} from "./color/derive";
import { contrastRatio, formatHex, inSrgbGamut, oklchToRgb, parseHex, type Rgb } from "./color/oklch";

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
    // Translucent muted text (e.g. `text-textMuted/65` or `color: rgb(var(--c-text-muted) / 0.7)`)
    // drops below 4.5:1 by construction. Text that wants to be quieter than
    // muted uses `text-faint`, which is opaque and held to 4.5:1 below.
    const parseAlpha = (raw: string, isTailwindBare: boolean): number => {
      const inner = raw.startsWith("[") && raw.endsWith("]") ? raw.slice(1, -1).trim() : raw.trim();
      if (/^\d*\.?\d+%$/.test(inner)) return Number.parseFloat(inner) / 100;
      if (/^\d*\.?\d+$/.test(inner)) return isTailwindBare ? Number.parseFloat(inner) / 100 : Number.parseFloat(inner);
      return Number.NaN;
    };
    const offenders: string[] = [];
    const walk = (dir: URL) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const child = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
        if (entry.isDirectory()) walk(child);
        else if (/\.(svelte|ts|css)$/.test(entry.name) && !/\.test\.ts$/.test(entry.name)) {
          const text = readFileSync(child, "utf8");
          for (const hit of text.matchAll(/(?<![\w\-/[])(?:[\w-]+:)*text-textMuted\/(\d+(?:\.\d+)?|\[[^\]]+\])(?![\w/])/g)) {
            const alpha = parseAlpha(hit[1], !hit[1].startsWith("["));
            if (!Number.isFinite(alpha) || alpha < 1) offenders.push(`${entry.name}: ${hit[0]}`);
          }
          const accentHit = text.match(/(?<![\w\-/[])(?:placeholder:)?text-accent\/(?:60|70|80)(?![\w/])/);
          if (accentHit) offenders.push(`${entry.name}: ${accentHit[0]}`);
          for (const hit of text.matchAll(/(?<![-\w])color\s*:\s*rgba?\(\s*var\(\s*--c-text-muted\s*\)\s*\/\s*([^)\s]+)\s*\)/gi)) {
            const alpha = parseAlpha(hit[1], false);
            if (!Number.isFinite(alpha) || alpha < 1) offenders.push(`${entry.name}: ${hit[0]}`);
          }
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

    it("keeps muted text, and light faint text, at 4.5:1 on 12% accent and 6% warn tints over every surface", () => {
      const accent = triplet(theme, "c-accent");
      const warn = triplet(theme, "c-warn");
      const muted = triplet(theme, "c-text-muted");
      const faint = triplet(theme, "c-text-faint");
      for (const surface of surfaces) {
        const accentTint = over(accent, surface, MUTED_ACCENT_TINT_ALPHA);
        const warnTint = over(warn, surface, MUTED_WARN_TINT_ALPHA);
        for (const tint of [accentTint, warnTint]) {
          expect(contrastRatio(muted, tint)).toBeGreaterThanOrEqual(TEXT_MIN);
          if (theme === "light") expect(contrastRatio(faint, tint)).toBeGreaterThanOrEqual(TEXT_MIN);
        }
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
      // The code background (viewer pane, panels it can sit in) plus the paints
      // that land under code: the added and removed row tints the diff viewer
      // uses (bg-ok/15, bg-danger/15) and the selected-line accent tint.
      const codeBackgrounds: Rgb[] = [
        ...surfaces,
        ...surfaces.flatMap((surface) => [
          over(triplet(theme, "c-ok"), surface, 0.15),
          over(triplet(theme, "c-danger"), surface, 0.15),
          over(triplet(theme, "c-accent"), surface, 0.15),
        ]),
      ];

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

      it.each(names)("keeps %s at 4.5:1 on the code background, the diff row tints and a selected line", (name) => {
        const colour = syntaxColour(name);
        for (const bg of codeBackgrounds) {
          expect(contrastRatio(colour, bg), `${name} on rgb(${bg.map(Math.round).join(" ")})`).toBeGreaterThanOrEqual(TEXT_MIN);
        }
      });

      it.each(names)("keeps %s at 4.5:1 on a changed word, whose tint lies over its row's", (name) => {
        const viewer = readFileSync(new URL("../components/DiffViewer.svelte", import.meta.url), "utf8");
        const colour = syntaxColour(name);
        // The rows sit on the page ground, not on a panel.
        expect(viewer).toMatch(/bind:this=\{rootEl\} class="[^"]*\bbg-background\b/);
        for (const [role, type] of [["ok", "add"], ["danger", "del"]] as const) {
          const word = viewer.match(new RegExp(`'([^']*\\bbg-${role}/(\\d+) font-semibold[^']*)'`));
          const row = viewer.match(new RegExp(`line\\.type === "${type}"\\s*\\? "bg-${role}/(\\d+)"`));
          if (!word || !row) throw new Error(`no ${type} word or row tint in DiffViewer.svelte`);
          // The fill alone is too faint to find a word by.
          expect(word[1]).toContain(`underline decoration-${role}`);
          const fill = triplet(theme, `c-${role}`);
          const bg = over(fill, over(fill, triplet(theme, "c-bg"), Number(row[1]) / 100), Number(word[2]) / 100);
          expect(contrastRatio(colour, bg), `${name} on a changed ${type} word`).toBeGreaterThanOrEqual(TEXT_MIN);
        }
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

    describe("terminal ANSI colours and find highlights", () => {
      const terminal = triplet(theme, "c-surface");
      const COLOURS = ["red", "green", "yellow", "blue", "magenta", "cyan"] as const;

      /** The colour a token's value paints: every form the ANSI block uses, and nothing else. */
      function resolve(value: string): Rgb {
        const mix = value.match(/^color-mix\(in srgb, (.+) (\d+)%, (.+)\)$/);
        if (mix) return over(resolve(mix[1]), resolve(mix[3]), Number(mix[2]) / 100);
        const role = value.match(/^rgb\(var\(--([a-z-]+)\)\)$/);
        if (role) return triplet(theme, role[1]);
        const alias = value.match(/^var\(--([a-z-]+)\)$/);
        if (alias) return token(alias[1]);
        const lch = value.match(/^oklch\(([\d.]+) ([\d.]+) ([\d.]+)\)$/);
        if (lch) return oklchToRgb({ l: Number(lch[1]), c: Number(lch[2]), h: Number(lch[3]) });
        const named = parseHex(value === "white" ? "#ffffff" : value === "black" ? "#000000" : value);
        if (!named) throw new Error(`unreadable colour in the ${theme} theme: ${value}`);
        return named;
      }

      function token(name: string): Rgb {
        const match = blocks[theme].match(new RegExp(`--${name}:\\s*([^;]+);`));
        if (!match) throw new Error(`missing --${name} in the ${theme} theme`);
        return resolve(match[1].trim());
      }

      it("keeps every colour but black at 4.5:1 on the terminal's surface", () => {
        for (const name of [...COLOURS, "white"].flatMap((colour) => [colour, `bright-${colour}`]).concat("bright-black")) {
          expect(contrastRatio(token(`gp-ansi-${name}`), terminal), name).toBeGreaterThanOrEqual(TEXT_MIN);
        }
      });

      it("shows black on the terminal's surface and keeps it readable on a coloured bar", () => {
        // Both cannot reach 4.5:1: htop and tmux draw black on green, so that
        // use keeps the floor and black goes as far from the surface as it allows.
        const black = token("gp-ansi-black");
        expect(contrastRatio(black, terminal)).toBeGreaterThanOrEqual(1.3);
        for (const colour of COLOURS) {
          expect(contrastRatio(black, token(`gp-ansi-${colour}`)), colour).toBeGreaterThanOrEqual(TEXT_MIN);
          expect(contrastRatio(black, token(`gp-ansi-bright-${colour}`)), `bright ${colour}`).toBeGreaterThanOrEqual(TEXT_MIN);
        }
        expect(contrastRatio(token("gp-ansi-white"), black)).toBeGreaterThanOrEqual(TEXT_MIN);
      });

      it.each(COLOURS)("gives bright %s its own colour, with no less contrast than the normal one", (colour) => {
        const normal = token(`gp-ansi-${colour}`);
        const bright = token(`gp-ansi-bright-${colour}`);
        expect(contrastRatio(bright, terminal)).toBeGreaterThan(contrastRatio(normal, terminal) * 1.1);
      });

      it("draws find highlights in roles that stand out from the surface", () => {
        expect(css).toContain("--color-warn: rgb(var(--c-warn));");
        expect(css).toContain("--accent-color: rgb(var(--c-accent));");
        for (const role of ["c-warn", "c-accent"]) {
          expect(contrastRatio(triplet(theme, role), terminal)).toBeGreaterThanOrEqual(3);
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

  describe("TAB_COLOR_INK and TAB_COLOR_ON_INK monogram pairs", () => {
    it.each(TAB_COLORS)("keeps %s tile initials at 4.5:1 or higher", (color) => {
      const fill = parseHex(TAB_COLOR_INK[color]);
      const ink = parseHex(TAB_COLOR_ON_INK[color]);
      expect(fill, `TAB_COLOR_INK.${color}`).not.toBeNull();
      expect(ink, `TAB_COLOR_ON_INK.${color}`).not.toBeNull();
      expect(contrastRatio(ink!, fill!)).toBeGreaterThanOrEqual(TEXT_MIN);
    });

    it("consumes TAB_COLOR_ON_INK instead of hardcoded text-white in RepoLogo and RepoLogoChoices", () => {
      for (const file of ["../components/RepoLogo.svelte", "../components/RepoLogoChoices.svelte"]) {
        const source = readFileSync(new URL(file, import.meta.url), "utf8");
        expect(source, file).toContain("TAB_COLOR_ON_INK[tile]");
        expect(source, file).not.toMatch(/\btext-white\b/);
      }
    });
  });
});
