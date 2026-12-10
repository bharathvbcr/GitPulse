import { describe, expect, it } from "vitest";
import { deriveTokens, SHIPPED_CONTRAST, SYNTAX_MIN } from "../color/derive";
import { TEXT_MIN } from "../color/guard";
import { contrastRatio, parseHex, rgbToOklch } from "../color/oklch";
import {
  MIN_STATUS_ACCENT_SEPARATION,
  clearHueFromAccent,
  codeBackgroundsFromTokens,
  normalizeCustomTheme,
  signedHueDistance,
} from "./themeNormalize";
import { THEME_SCHEMA_ID, validateTheme, type GitPulseTheme } from "./themeSchema";

function validated(raw: Record<string, unknown>): GitPulseTheme {
  const res = validateTheme({ schema: THEME_SCHEMA_ID, ...raw });
  if (!res.ok) throw new Error(`fixture invalid: ${JSON.stringify(res.errors)}`);
  return res.theme;
}

describe("normalizeCustomTheme", () => {
  it("clears colliding status hues >= 30 deg from vibrant accents and fits low-contrast syntax and ansi overrides", () => {
    const raw = validated({
      name: "Unsafe Native",
      appearance: "dark",
      colors: {
        base: "#121622",
        accent: "#e5484d", // vibrant red
        danger: "#e5484d", // collides with accent
        ok: "#1a221c", // unreadable dark green on dark base
        warn: "#f5a623", // already readable and far from red
        info: "#60a5fa", // already readable and far from red
      },
      syntax: {
        keyword: "#181d2b", // unreadable on dark base
        string: "#7ee787", // already readable across all 12 code backgrounds
      },
      ansi: {
        red: "#201418", // unreadable on dark base
        brightWhite: "#f8fafc", // already readable
      },
    });

    const result = normalizeCustomTheme(raw);
    expect(result.ok).toBe(true);
    if (!result.ok) return;

    expect(result.adjustedPaths).toContain("colors.danger");
    expect(result.adjustedPaths).toContain("colors.ok");
    expect(result.adjustedPaths).toContain("syntax.keyword");
    expect(result.adjustedPaths).toContain("ansi.red");
    // Already-safe tokens should remain untouched.
    expect(result.adjustedPaths).not.toContain("colors.warn");
    expect(result.adjustedPaths).not.toContain("colors.info");
    expect(result.adjustedPaths).not.toContain("syntax.string");
    expect(result.adjustedPaths).not.toContain("ansi.brightWhite");
    expect(result.theme.colors.warn).toBe("#f5a623");
    expect(result.theme.syntax?.string).toBe("#7ee787");
    expect(result.theme.ansi?.brightWhite).toBe("#f8fafc");

    // Verify 30-degree separation between accent and danger.
    const accentOklch = rgbToOklch(parseHex(result.theme.colors.accent)!);
    const dangerOklch = rgbToOklch(parseHex(result.theme.colors.danger!)!);
    expect(Math.abs(signedHueDistance(accentOklch.h, dangerOklch.h))).toBeGreaterThanOrEqual(
      MIN_STATUS_ACCENT_SEPARATION - 1.5,
    );

    // Verify deriveTokens passes and every normalized syntax/ansi token meets contrast.
    const derived = deriveTokens(
      { ...result.theme.colors, contrast: result.theme.colors.contrast ?? SHIPPED_CONTRAST },
      result.theme.appearance,
    );
    expect(derived.ok).toBe(true);
    if (!derived.ok) return;

    const codeBgs = codeBackgroundsFromTokens(derived.tokens);
    const keywordRgb = parseHex(result.theme.syntax!.keyword!)!;
    for (const bg of codeBgs) {
      expect(contrastRatio(keywordRgb, bg)).toBeGreaterThanOrEqual(SYNTAX_MIN);
    }

    const bgRgb = derived.tokens["--c-bg"].split(" ").map(Number) as [number, number, number];
    const ansiRedRgb = parseHex(result.theme.ansi!.red!)!;
    expect(contrastRatio(ansiRedRgb, bgRgb)).toBeGreaterThanOrEqual(TEXT_MIN);

    // Idempotent: re-normalizing the output makes zero further adjustments.
    const secondPass = normalizeCustomTheme(result.theme);
    expect(secondPass.ok).toBe(true);
    if (!secondPass.ok) return;
    expect(secondPass.adjustedPaths).toEqual([]);
    expect(secondPass.theme).toEqual(result.theme);
  });

  it("rejects themes that cannot satisfy deriveTokens() contrast thresholds", () => {
    const unfixable = validated({
      name: "Mid Gray",
      appearance: "dark",
      colors: { base: "#808080", accent: "#808080" },
    });

    const result = normalizeCustomTheme(unfixable);
    expect(result.ok).toBe(false);
    if (result.ok) return;
    expect(result.errors.length).toBeGreaterThan(0);
    expect(result.errors.some((e) => e.path.startsWith("--c-"))).toBe(true);
  });

  it("leaves status hues alone when the accent is achromatic", () => {
    const neutralAccent = rgbToOklch([180, 180, 180]);
    expect(clearHueFromAccent(20, neutralAccent)).toBe(20);
  });
});
