import { readFileSync, readdirSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { tokenClass } from "../files/syntaxHighlight";
import { BRANCH_PALETTE_LIGHT } from "../canvas/Palette";
import { TAB_COLORS, TAB_COLOR_DARK_INK, TAB_COLOR_INK, TAB_COLOR_INK_HIGH_CONTRAST, TAB_COLOR_ON_INK } from "../repos/tabColors";
import { ACCENTS } from "./accents";
import { TEXT_MIN, NON_TEXT_MIN } from "./color/guard";
import { SHIPPED_BASE_HEX, SHIPPED_CONTRAST, deriveTokens, type TokenKey } from "./color/derive";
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
  const lightSurfaces: [number, number, number][] = [
    rgbVariable("c-bg"),
    rgbVariable("c-surface"),
    rgbVariable("c-surface-hover"),
  ];
  const statusRoles = ["c-ok", "c-warn", "c-danger", "c-info", "c-unknown"] as const;

  it("keeps ordinary text and accent text above WCAG AA on the darkest light surface", () => {
    expect(contrast(rgbVariable("c-text-muted"), lightHover)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(rgbVariable("c-accent"), lightHover)).toBeGreaterThanOrEqual(4.5);
  });

  it("keeps muted text above WCAG AA on 10%, 12%, and 15% accent tints across all preset accents and light surfaces", () => {
    const muted = rgbVariable("c-text-muted");
    for (const preset of ACCENTS) {
      for (const surface of lightSurfaces) {
        for (const alpha of [0.1, 0.12, 0.15]) {
          const tinted = composite(preset.rgb.light, surface, alpha);
          expect(
            contrast(muted, tinted),
            `muted on ${alpha * 100}% ${preset.id} over rgb(${surface.join(" ")})`,
          ).toBeGreaterThanOrEqual(4.5);
        }
      }
    }
  });

  it("keeps muted text above WCAG AA on 10% and 15% status tints over all light surfaces", () => {
    const muted = rgbVariable("c-text-muted");
    for (const role of statusRoles) {
      const fill = rgbVariable(role);
      for (const surface of lightSurfaces) {
        for (const alpha of [0.1, 0.15]) {
          const tinted = composite(fill, surface, alpha);
          expect(
            contrast(muted, tinted),
            `muted on ${alpha * 100}% ${role} over rgb(${surface.join(" ")})`,
          ).toBeGreaterThanOrEqual(4.5);
        }
      }
    }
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

  it("forbids scoped CSS opacity dimming on non-disabled text spans", () => {
    // Dimming text via CSS `opacity` multiplies against the background and drops
    // contrast below 4.5:1 (and degrades Windows Forced Colors mode). Use opaque
    // `rgb(var(--c-text-faint))` instead.
    const offenders: string[] = [];
    const walk = (dir: URL) => {
      for (const entry of readdirSync(dir, { withFileTypes: true })) {
        const child = new URL(entry.name + (entry.isDirectory() ? "/" : ""), dir);
        if (entry.isDirectory()) walk(child);
        else if (/\.svelte$/.test(entry.name)) {
          const text = readFileSync(child, "utf8");
          for (const styleMatch of text.matchAll(/<style\b[^>]*>([\s\S]*?)<\/style>/g)) {
            const stripped = styleMatch[1]
              .replace(/\/\*[\s\S]*?\*\//g, "")
              .replace(/@keyframes\s+[^{]+\{(?:[^{}]|\{[^{}]*\})*\}/g, "");
            for (const ruleMatch of stripped.matchAll(/([^{};@]+)\{([^{}]*)\}/g)) {
              const selector = ruleMatch[1].trim();
              const body = ruleMatch[2];
              if (!/\bopacity\s*:\s*(?:0?\.\d+|0)\b/.test(body)) continue;
              if (/:disabled|\.disabled|\[disabled\]|\[aria-disabled/.test(selector)) continue;
              if (/(?:^|[\s>+~])span(?=$|[\s.:#[>+~,])|\.(?:chip-count|inspector-key)\b/.test(selector)) {
                offenders.push(`${entry.name}: ${selector}`);
              }
            }
          }
        }
      }
    };
    walk(new URL("../../", import.meta.url));
    expect(offenders).toEqual([]);
  });

  it("pairs every TAB_COLOR_INK swatch with an accessible TAB_COLOR_ON_INK foreground", () => {
    for (const color of TAB_COLORS) {
      const bg = parseHex(TAB_COLOR_INK[color]);
      const fg = parseHex(TAB_COLOR_ON_INK[color]);
      expect(bg, `TAB_COLOR_INK.${color}`).not.toBeNull();
      expect(fg, `TAB_COLOR_ON_INK.${color}`).not.toBeNull();
      expect(
        contrastRatio(fg!, bg!),
        `${color}: ${TAB_COLOR_ON_INK[color]} on ${TAB_COLOR_INK[color]}`,
      ).toBeGreaterThanOrEqual(TEXT_MIN);
    }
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

    it("keeps muted text at 4.5:1 on every surface, 10%/12% preset accent tints, and 10% status tints", () => {
      const muted = triplet(theme, "c-text-muted");
      for (const surface of surfaces) {
        expect(contrastRatio(muted, surface)).toBeGreaterThanOrEqual(TEXT_MIN);
        for (const preset of ACCENTS) {
          for (const alpha of [0.1, 0.12]) {
            expect(
              contrastRatio(muted, over(preset.rgb[theme], surface, alpha)),
              `muted on ${alpha * 100}% ${preset.id} (${theme})`,
            ).toBeGreaterThanOrEqual(TEXT_MIN);
          }
        }
        for (const role of ROLES) {
          expect(
            contrastRatio(muted, over(triplet(theme, `c-${role}`), surface, 0.1)),
            `muted on 10% ${role} (${theme})`,
          ).toBeGreaterThanOrEqual(TEXT_MIN);
        }
      }
    });

    if (theme === "light") {
      it("keeps muted and faint text at 4.5:1 on 15% preset accent tints and 15% status tints over every light surface", () => {
        for (const token of ["c-text-muted", "c-text-faint"] as const) {
          const ink = triplet(theme, token);
          for (const surface of surfaces) {
            for (const preset of ACCENTS) {
              expect(
                contrastRatio(ink, over(preset.rgb[theme], surface, 0.15)),
                `${token} on 15% ${preset.id}`,
              ).toBeGreaterThanOrEqual(TEXT_MIN);
            }
            for (const role of ROLES) {
              expect(
                contrastRatio(ink, over(triplet(theme, `c-${role}`), surface, 0.15)),
                `${token} on 15% ${role}`,
              ).toBeGreaterThanOrEqual(TEXT_MIN);
            }
          }
        }
      });
    }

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

    it("keeps muted text readable on 10% and 12% accent tints over every surface", () => {
      const accent = triplet(theme, "c-accent");
      const muted = triplet(theme, "c-text-muted");
      const faint = triplet(theme, "c-text-faint");
      for (const surface of surfaces) {
        for (const alpha of [0.1, 0.12]) {
          const tinted = over(accent, surface, alpha);
          expect(
            contrastRatio(muted, tinted),
            `${theme} muted on accent/${alpha * 100}`,
          ).toBeGreaterThanOrEqual(TEXT_MIN);
          if (theme === "light") {
            expect(
              contrastRatio(faint, tinted),
              `light faint on accent/${alpha * 100}`,
            ).toBeGreaterThanOrEqual(TEXT_MIN);
          }
        }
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

      it("keeps primary text readable on stacked word-diff highlights (15% row + 25% word)", () => {
        const primary = triplet(theme, "c-text");
        for (const role of ["ok", "danger"] as const) {
          const tint = triplet(theme, `c-${role}`);
          for (const surface of surfaces) {
            const rowBg = over(tint, surface, 0.15);
            const wordBg = over(tint, rowBg, 0.25);
            expect(
              contrastRatio(primary, wordBg),
              `${theme} c-text on stacked ${role} word diff`,
            ).toBeGreaterThanOrEqual(TEXT_MIN);
          }
        }
        const diffViewer = readFileSync(new URL("../components/DiffViewer.svelte", import.meta.url), "utf8");
        expect(diffViewer).not.toContain("bg-ok/35");
        expect(diffViewer).not.toContain("bg-danger/35");
        expect(diffViewer).toContain("bg-ok/25");
        expect(diffViewer).toContain("bg-danger/25");
        expect(diffViewer).toContain("text-textPrimary");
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

      it.each(names)("keeps %s at 4.5:1 on the code background, the diff row tints and a selected line", (name) => {
        const colour = syntaxColour(name);
        for (const bg of codeBackgrounds) {
          expect(contrastRatio(colour, bg), `${name} on rgb(${bg.map(Math.round).join(" ")})`).toBeGreaterThanOrEqual(TEXT_MIN);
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

    it("keeps gp-surface-tint secondary text at 4.5:1 over its opaque 4% accent blend", () => {
      const tintBlock = css.slice(css.indexOf("@utility gp-surface-tint"), css.indexOf("/* ---- Page layout"));
      expect(tintBlock).toContain("background-color: rgb(var(--c-surface));");
      expect(tintBlock).toContain("linear-gradient(rgb(var(--c-accent) / 0.04), rgb(var(--c-accent) / 0.04))");
      const fill = over(triplet(theme, "c-accent"), triplet(theme, "c-surface"), 0.04);
      expect(contrastRatio(triplet(theme, "c-text"), fill)).toBeGreaterThanOrEqual(TEXT_MIN);
      expect(contrastRatio(triplet(theme, "c-text-muted"), fill)).toBeGreaterThanOrEqual(TEXT_MIN);
    });
  });

  describe("TAB_COLOR_INK and TAB_COLOR_DARK_INK contrast", () => {
    const WHITE: Rgb = [255, 255, 255];
    const darkSurfaces = ["c-bg", "c-surface", "c-surface-hover"].map((name) => triplet("dark", name));

    it.each(TAB_COLORS)("keeps TAB_COLOR_INK.%s at 4.5:1 against white for RepoLogo initials", (color) => {
      const swatch = parseHex(TAB_COLOR_INK[color]);
      expect(swatch, `invalid hex for TAB_COLOR_INK.${color}`).not.toBeNull();
      expect(contrastRatio(WHITE, swatch!)).toBeGreaterThanOrEqual(TEXT_MIN);
    });

    it.each(TAB_COLORS)("keeps TAB_COLOR_DARK_INK.%s at 4.5:1 on every dark surface for RepoTabBar", (color) => {
      const ink = parseHex(TAB_COLOR_DARK_INK[color]);
      expect(ink, `invalid hex for TAB_COLOR_DARK_INK.${color}`).not.toBeNull();
      for (const surface of darkSurfaces) {
        expect(contrastRatio(ink!, surface)).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });
  });

  describe("no opacity dimming on readable text containers", () => {
    it("does not apply opacity dimming to active text containers in FleetView, ConflictEditor, or ConflictComparison", () => {
      const fleet = readFileSync(new URL("../components/FleetView.svelte", import.meta.url), "utf8");
      const conflictEditor = readFileSync(new URL("../components/ConflictEditor.svelte", import.meta.url), "utf8");
      const conflictComparison = readFileSync(new URL("../components/ConflictComparison.svelte", import.meta.url), "utf8");

      // FleetView recent rows must use opaque inactive styling rather than opacity-60.
      expect(fleet).not.toMatch(/row\.presence\s*===\s*['"]recent['"][^}]*opacity-/);

      // ConflictEditor summary spans and ConflictComparison side-heading spans must use opaque text tokens.
      expect(conflictEditor).not.toMatch(/\.custom-resolution\s+summary\s+span\s*\{[^}]*opacity\s*:/);
      expect(conflictEditor).not.toMatch(/\.unchanged-context\s+summary\s+span\s*\{[^}]*opacity\s*:/);
      expect(conflictComparison).not.toMatch(/\.side-heading\s+strong\s+span\s*\{[^}]*opacity\s*:/);
    });
  });

  describe("accent-tinted muted text, scoped opacity, badge swatches, and word diffs", () => {
    it("keeps light --c-text-muted >= 4.5:1 over bg-accent/10 and bg-accent/12 on all light surfaces", () => {
      const muted = triplet("light", "c-text-muted");
      const accent = triplet("light", "c-accent");
      const surfaces = ["c-bg", "c-surface", "c-surface-hover"].map((name) => triplet("light", name));
      for (const surface of surfaces) {
        expect(contrastRatio(muted, over(accent, surface, 0.1))).toBeGreaterThanOrEqual(TEXT_MIN);
        expect(contrastRatio(muted, over(accent, surface, 0.12))).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    });

    it("keeps scoped text rules in CodeGraphCanvas and ConflictEditor free of sub-AA opacity dimming", () => {
      const codeGraph = readFileSync(new URL("../components/CodeGraphCanvas.svelte", import.meta.url), "utf8");
      const conflictEditor = readFileSync(new URL("../components/ConflictEditor.svelte", import.meta.url), "utf8");
      expect(codeGraph).not.toMatch(/\.chip-count\s*\{[^}]*opacity\s*:/);
      expect(codeGraph).not.toMatch(/\.inspector-key\s*\{[^}]*opacity\s*:/);
      expect(codeGraph).not.toMatch(/\.map-help\s+span\s*\{[^}]*opacity\s*:/);
      expect(conflictEditor).not.toMatch(/\.unchanged-context\s+summary\s+span\s*\{[^}]*opacity\s*:/);
      expect(conflictEditor).not.toMatch(/\.custom-resolution\s+summary\s+span\s*\{[^}]*opacity\s*:/);
    });

    it("keeps every TAB_COLOR_INK badge swatch >= 4.5:1 and TAB_COLOR_INK_HIGH_CONTRAST >= 5.5:1 against white", () => {
      const WHITE: Rgb = [255, 255, 255];
      for (const color of TAB_COLORS) {
        const std = parseHex(TAB_COLOR_INK[color]);
        const hc = parseHex(TAB_COLOR_INK_HIGH_CONTRAST[color]);
        expect(std, `TAB_COLOR_INK.${color}`).not.toBeNull();
        expect(hc, `TAB_COLOR_INK_HIGH_CONTRAST.${color}`).not.toBeNull();
        expect(contrastRatio(WHITE, std!), `standard ${color}`).toBeGreaterThanOrEqual(TEXT_MIN);
        expect(contrastRatio(WHITE, hc!), `high-contrast ${color}`).toBeGreaterThanOrEqual(5.5);
      }
    });

    it("keeps word-level diff highlights readable in DiffViewer in standard and high-contrast modes", () => {
      const diffViewer = readFileSync(new URL("../components/DiffViewer.svelte", import.meta.url), "utf8");
      expect(diffViewer).not.toContain("bg-ok/35");
      expect(diffViewer).not.toContain("bg-danger/35");
      expect(diffViewer).toContain("gp-diff-word-add");
      expect(diffViewer).toContain("gp-diff-word-del");

      for (const theme of ["dark", "light"] as const) {
        const text = triplet(theme, "c-text");
        const surfaces = ["c-bg", "c-surface", "c-surface-hover"].map((name) => triplet(theme, name));
        for (const [role, onRole] of [
          ["c-ok", "c-on-ok"],
          ["c-danger", "c-on-danger"],
        ] as const) {
          const fill = triplet(theme, role);
          const onFill = triplet(theme, onRole);
          for (const surface of surfaces) {
            const rowTint = over(fill, surface, 0.15);
            const wordTint = over(fill, rowTint, 0.25);
            expect(contrastRatio(text, wordTint), `${theme} ${role} word tint`).toBeGreaterThanOrEqual(TEXT_MIN);
          }
          expect(contrastRatio(onFill, fill), `${theme} ${role} solid ink pair`).toBeGreaterThanOrEqual(5.5);
        }
      }
    });
  });

  describe("high-contrast token layer (data-contrast='more' and prefers-contrast: more)", () => {
    const HIGH_CONTRAST_MIN = 5.5;

    function extractBlock(header: string): string {
      const start = css.indexOf(header);
      expect(start, `missing CSS block: ${header}`).toBeGreaterThan(-1);
      const brace = css.indexOf("{", start);
      let depth = 0;
      for (let i = brace; i < css.length; i += 1) {
        if (css[i] === "{") depth += 1;
        else if (css[i] === "}") {
          depth -= 1;
          if (depth === 0) return css.slice(brace + 1, i);
        }
      }
      throw new Error(`unterminated CSS block: ${header}`);
    }

    function tripletFrom(block: string, name: string): Rgb {
      const match = block.match(new RegExp(`--${name}:\\s*(\\d+)\\s+(\\d+)\\s+(\\d+)`));
      if (!match) throw new Error(`missing --${name}`);
      return [Number(match[1]), Number(match[2]), Number(match[3])];
    }

    const hcSelectors = [
      { label: "data-contrast dark", theme: "dark" as const, header: 'html.dark[data-contrast="more"]' },
      { label: "data-contrast light", theme: "light" as const, header: 'html.light[data-contrast="more"]' },
      { label: "prefers-contrast dark", theme: "dark" as const, header: 'html.dark:not([data-contrast="standard"])' },
      { label: "prefers-contrast light", theme: "light" as const, header: 'html.light:not([data-contrast="standard"])' },
    ];

    describe.each(hcSelectors)("$label", ({ theme, header }) => {
      const hcBlock = extractBlock(header);
      const surfaces = ["c-bg", "c-surface", "c-surface-hover"].map((name) => triplet(theme, name));

      it("elevates --c-text-muted and --c-text-faint to >= 5.5:1 on every surface and accent tint", () => {
        const muted = tripletFrom(hcBlock, "c-text-muted");
        const faint = tripletFrom(hcBlock, "c-text-faint");
        const accent = tripletFrom(hcBlock, "c-accent");
        for (const surface of surfaces) {
          expect(contrastRatio(muted, surface)).toBeGreaterThanOrEqual(HIGH_CONTRAST_MIN);
          expect(contrastRatio(faint, surface)).toBeGreaterThanOrEqual(HIGH_CONTRAST_MIN);
          expect(contrastRatio(muted, over(accent, surface, 0.1))).toBeGreaterThanOrEqual(HIGH_CONTRAST_MIN);
        }
      });

      it("strengthens --c-border to >= 3:1 UI boundary contrast on every surface", () => {
        const border = tripletFrom(hcBlock, "c-border");
        for (const surface of surfaces) {
          expect(contrastRatio(border, surface)).toBeGreaterThanOrEqual(NON_TEXT_MIN);
        }
      });

      it("keeps high-contrast status and accent ink pairs >= 5.5:1", () => {
        for (const role of [...ROLES, "accent"] as const) {
          const fill = tripletFrom(hcBlock, `c-${role}`);
          const onFill = tripletFrom(hcBlock, `c-on-${role}`);
          expect(contrastRatio(onFill, fill), `${role} ink pair`).toBeGreaterThanOrEqual(HIGH_CONTRAST_MIN);
          for (const surface of surfaces) {
            expect(contrastRatio(fill, surface), `${role} on surface`).toBeGreaterThanOrEqual(HIGH_CONTRAST_MIN);
          }
        }
      });
    });
  });

  it("keeps every light branch lane color >= 4.5:1 even on selected light commit rows", () => {
    const selectedLightRow = parseHex("#d6d9ef")!;
    for (const hex of BRANCH_PALETTE_LIGHT) {
      const rgb = parseHex(hex);
      expect(rgb, hex).not.toBeNull();
      expect(contrastRatio(rgb!, selectedLightRow), `${hex} on selected row`).toBeGreaterThanOrEqual(TEXT_MIN);
    }
  });
});
