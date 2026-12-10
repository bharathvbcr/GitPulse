import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { THEME_PRESETS } from "../appearance/presets";
import {
  ANSI_KEYS,
  SHIPPED_BASE_HEX,
  SHIPPED_CONTRAST,
  SHIPPED_LADDER,
  deriveTokens,
  type AnsiKey,
  type Appearance,
} from "./derive";
import { TEXT_MIN } from "./guard";
import { contrastRatio, parseHex, type Rgb } from "./oklch";

const css = readFileSync(new URL("../../../app.css", import.meta.url), "utf8");

const NORMAL_TO_BRIGHT: readonly (readonly [AnsiKey, AnsiKey])[] = [
  ["--gp-ansi-black", "--gp-ansi-bright-black"],
  ["--gp-ansi-red", "--gp-ansi-bright-red"],
  ["--gp-ansi-green", "--gp-ansi-bright-green"],
  ["--gp-ansi-yellow", "--gp-ansi-bright-yellow"],
  ["--gp-ansi-blue", "--gp-ansi-bright-blue"],
  ["--gp-ansi-magenta", "--gp-ansi-bright-magenta"],
  ["--gp-ansi-cyan", "--gp-ansi-bright-cyan"],
  ["--gp-ansi-white", "--gp-ansi-bright-white"],
];

function triplet(text: string): Rgb {
  const [r, g, b] = text.split(" ").map(Number);
  return [r, g, b];
}

function parseAnsiBlock(block: string): Record<AnsiKey, string> {
  const out: Partial<Record<AnsiKey, string>> = {};
  for (const key of ANSI_KEYS) {
    const match = block.match(new RegExp(`${key}:\\s*(#[0-9a-f]{6})\\s*;`, "i"));
    expect(match, `${key} missing or not hex`).not.toBeNull();
    if (match) out[key] = match[1].toLowerCase();
  }
  return out as Record<AnsiKey, string>;
}

function themeBlock(appearance: Appearance): string {
  const start = css.indexOf(`html.${appearance} {`);
  expect(start).toBeGreaterThan(-1);
  return css.slice(start, css.indexOf("\n  }", start));
}

function highContrastBlock(appearance: Appearance): string {
  const mediaStart = css.indexOf("@media (prefers-contrast: more) {");
  expect(mediaStart).toBeGreaterThan(-1);
  const mediaSlice = css.slice(mediaStart, css.indexOf("\n  /* Bubble primitives", mediaStart));
  const selector = appearance === "dark" ? ":root,\n    html.dark {" : "html.light {";
  const start = mediaSlice.indexOf(selector);
  expect(start, `high-contrast ${appearance} block missing`).toBeGreaterThan(-1);
  return mediaSlice.slice(start, mediaSlice.indexOf("\n    }", start));
}

describe("derived 16-color ANSI palettes", () => {
  it.each(["dark", "light"] as const)(
    "derives 16 distinct, contrast-guarded ANSI colors for shipped %s",
    (appearance) => {
      const accent = appearance === "dark" ? "#809eff" : "#3040af";
      const result = deriveTokens(
        { base: SHIPPED_BASE_HEX[appearance], accent, contrast: SHIPPED_CONTRAST },
        appearance,
      );
      expect(result.ok).toBe(true);
      if (!result.ok) return;

      const surface = triplet(result.tokens["--c-surface"]);
      const values = ANSI_KEYS.map((key) => result.ansi[key]);
      expect(new Set(values).size).toBe(16);

      for (const [normal, bright] of NORMAL_TO_BRIGHT) {
        expect(result.ansi[bright], `${appearance} ${bright} duplicates ${normal}`).not.toBe(
          result.ansi[normal],
        );
      }

      for (const key of ANSI_KEYS) {
        const rgb = parseHex(result.ansi[key]);
        expect(rgb, `${key} must be valid hex`).not.toBeNull();
        expect(contrastRatio(rgb!, surface), `${appearance} ${key}`).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    },
  );

  it.each(THEME_PRESETS.map((preset) => [preset.id, preset] as const))(
    "preset %s derives 16 distinct ANSI colors passing contrast against its terminal background",
    (_id, preset) => {
      const result = deriveTokens(
        {
          base: preset.theme.colors.base,
          accent: preset.theme.colors.accent,
          contrast: preset.theme.colors.contrast ?? SHIPPED_CONTRAST,
        },
        preset.theme.appearance,
      );
      expect(result.ok).toBe(true);
      if (!result.ok) return;

      const surface = triplet(result.tokens["--c-surface"]);
      const values = ANSI_KEYS.map((key) => result.ansi[key]);
      expect(new Set(values).size, `${preset.id} unique ANSI colors`).toBe(16);

      for (const [normal, bright] of NORMAL_TO_BRIGHT) {
        expect(result.ansi[bright], `${preset.id} ${bright} duplicates ${normal}`).not.toBe(
          result.ansi[normal],
        );
      }

      for (const key of ANSI_KEYS) {
        const rgb = parseHex(result.ansi[key]);
        expect(rgb).not.toBeNull();
        expect(contrastRatio(rgb!, surface), `${preset.id} ${key}`).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    },
  );
});

describe("shipped app.css ANSI tokens", () => {
  it.each(["dark", "light"] as const)(
    "defines 16 distinct, contrast-guarded --gp-ansi-* tokens in html.%s",
    (appearance) => {
      const ansi = parseAnsiBlock(themeBlock(appearance));
      expect(new Set(Object.values(ansi)).size).toBe(16);
      for (const [normal, bright] of NORMAL_TO_BRIGHT) {
        expect(ansi[bright], `${appearance} ${bright} duplicates ${normal}`).not.toBe(ansi[normal]);
      }
      const surface = SHIPPED_LADDER[appearance].surface;
      for (const key of ANSI_KEYS) {
        const rgb = parseHex(ansi[key])!;
        expect(contrastRatio(rgb, surface), `${appearance} ${key}`).toBeGreaterThanOrEqual(TEXT_MIN);
      }
    },
  );

  it.each(["dark", "light"] as const)(
    "defines 16 distinct AAA (>= 7:1) high-contrast ANSI overrides for %s under prefers-contrast: more",
    (appearance) => {
      const ansi = parseAnsiBlock(highContrastBlock(appearance));
      expect(new Set(Object.values(ansi)).size).toBe(16);
      for (const [normal, bright] of NORMAL_TO_BRIGHT) {
        expect(ansi[bright], `high-contrast ${appearance} ${bright}`).not.toBe(ansi[normal]);
      }
      const surface = SHIPPED_LADDER[appearance].surface;
      for (const key of ANSI_KEYS) {
        const rgb = parseHex(ansi[key])!;
        expect(contrastRatio(rgb, surface), `high-contrast ${appearance} ${key}`).toBeGreaterThanOrEqual(7.0);
      }
    },
  );
});
