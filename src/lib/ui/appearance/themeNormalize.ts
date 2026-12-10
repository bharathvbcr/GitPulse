/**
 * Shared custom-theme normalization and contrast-guard helpers.
 *
 * Enforces two invariants at theme ingress (native JSON import and preference
 * storage hydration) so unsafe hex overrides never enter the saved shelf or
 * bypass `deriveTokens()`:
 * - Status colors (`ok`, `warn`, `danger`, `info`) stay at least 30 degrees in
 *   OKLCH hue away from vibrant accents (`accent.c >= 0.04`) and readable on
 *   the theme's base surface.
 * - Custom `syntax` overrides meet `SYNTAX_MIN` (4.55:1) against all 12
 *   derived code backgrounds (3 surfaces + 9 diff/selection tints), and custom
 *   `ansi` overrides meet `TEXT_MIN` (4.5:1) against `--c-bg`.
 */
import {
  CODE_TINT_ALPHA,
  SHIPPED_CONTRAST,
  STATUS_HUES,
  SYNTAX_MIN,
  deriveTokens,
  type Appearance,
  type DeriveInputs,
  type SyntaxKey,
  type TokenKey,
} from "../color/derive";
import { ensureContrast, TEXT_MIN } from "../color/guard";
import {
  clampToGamut,
  contrastRatio,
  formatHex,
  normalizeHue,
  oklchToRgb,
  parseHex,
  rgbToOklch,
  type Oklch,
  type Rgb,
} from "../color/oklch";
import {
  ANSI_COLOR_KEYS,
  THEME_SYNTAX_KEYS,
  type AnsiColorKey,
  type GitPulseTheme,
  type ThemeColors,
  type ThemeError,
  type ThemeSyntaxKey,
} from "./themeSchema";

export const MIN_STATUS_ACCENT_SEPARATION = 30;
export const ACHROMATIC_ACCENT_CHROMA = 0.04;

const STATUS_ROLES = ["ok", "warn", "danger", "info"] as const;

export type ThemeNormalization =
  | {
      readonly ok: true;
      readonly theme: GitPulseTheme;
      /** Dotted token paths that were adjusted for contrast or hue separation. */
      readonly adjustedPaths: readonly string[];
    }
  | {
      readonly ok: false;
      readonly errors: readonly ThemeError[];
    };

/**
 * Shortest angular distance in degrees between two hues in `[-180, 180)`.
 */
export function signedHueDistance(fromHue: number, toHue: number): number {
  const delta = normalizeHue(toHue - fromHue);
  return delta >= 180 ? delta - 360 : delta;
}

/**
 * Rotates `statusHue` in OKLCH so it sits at least `minSeparation` degrees
 * away from vibrant accents (`accent.c >= 0.04`).
 */
export function clearHueFromAccent(
  statusHue: number,
  accent: Oklch,
  minSeparation = MIN_STATUS_ACCENT_SEPARATION,
): number {
  const normalized = normalizeHue(statusHue);
  if (!Number.isFinite(accent.c) || accent.c < ACHROMATIC_ACCENT_CHROMA) return normalized;
  const delta = signedHueDistance(accent.h, normalized);
  if (Math.abs(delta) >= minSeparation) return normalized;
  return delta >= 0
    ? normalizeHue(accent.h + minSeparation)
    : normalizeHue(accent.h - minSeparation);
}

/**
 * Adjusts `candidate` lightness in OKLCH until it reaches `TEXT_MIN` against
 * `base`, falling back to a readable neutral ink when the hue cannot pass.
 */
export function fitReadableColor(candidate: Rgb, base: Rgb, appearance: Appearance): Rgb {
  const direct = ensureContrast(candidate, base, TEXT_MIN);
  if (direct.ok) return direct.color;
  const lch = rgbToOklch(candidate);
  const targetL = appearance === "dark" ? 0.78 : 0.45;
  const shifted = oklchToRgb(clampToGamut({ l: targetL, c: lch.c, h: lch.h }));
  const retried = ensureContrast(shifted, base, TEXT_MIN);
  if (retried.ok) return retried.color;
  const fallback = appearance === "dark" ? [233, 237, 248] : [34, 40, 62];
  return [fallback[0], fallback[1], fallback[2]];
}

/**
 * Rotates a status color at least `MIN_STATUS_ACCENT_SEPARATION` degrees away
 * from vibrant accents and fits it to `TEXT_MIN` against `base`.
 */
export function clearAndFitStatusColor(
  candidate: Rgb | undefined,
  defaultHue: number,
  accent: Oklch,
  base: Rgb,
  appearance: Appearance,
): string {
  const sourceLch: Oklch = candidate
    ? rgbToOklch(candidate)
    : {
        l: appearance === "dark" ? 0.78 : 0.48,
        c: appearance === "dark" ? 0.15 : 0.14,
        h: defaultHue,
      };
  const safeHue = clearHueFromAccent(
    sourceLch.c >= ACHROMATIC_ACCENT_CHROMA ? sourceLch.h : defaultHue,
    accent,
  );
  const clearedRgb = oklchToRgb(
    clampToGamut({
      l: sourceLch.l,
      c: Math.max(sourceLch.c, 0.11),
      h: safeHue,
    }),
  );
  let fitted = fitReadableColor(clearedRgb, base, appearance);
  if (accent.c >= ACHROMATIC_ACCENT_CHROMA) {
    const fittedDelta = signedHueDistance(accent.h, rgbToOklch(fitted).h);
    if (Math.abs(fittedDelta) < MIN_STATUS_ACCENT_SEPARATION) {
      const nudge = signedHueDistance(accent.h, safeHue) >= 0 ? 4 : -4;
      const nudgedRgb = oklchToRgb(
        clampToGamut({
          l: sourceLch.l,
          c: Math.max(sourceLch.c, 0.11),
          h: normalizeHue(safeHue + nudge),
        }),
      );
      fitted = fitReadableColor(nudgedRgb, base, appearance);
    }
  }
  return formatHex(fitted);
}

function parseTriplet(triplet: string): Rgb {
  const [r, g, b] = triplet.split(" ").map(Number);
  return [r, g, b];
}

function parseRgbFunction(cssRgb: string): Rgb | null {
  const match = /^rgb\(\s*(\d+)\s+(\d+)\s+(\d+)\s*\)$/.exec(cssRgb.trim());
  if (!match) return null;
  return [Number(match[1]), Number(match[2]), Number(match[3])];
}

/**
 * Reconstructs the 12 code backgrounds (3 surfaces + 9 ok/danger/accent diff
 * and selection tints) from `deriveTokens()` output so syntax overrides are
 * guarded against the exact same backgrounds as shipped syntax tokens.
 */
export function codeBackgroundsFromTokens(
  tokens: Readonly<Record<TokenKey, string>>,
): readonly Rgb[] {
  const surfaces: readonly Rgb[] = [
    parseTriplet(tokens["--c-bg"]),
    parseTriplet(tokens["--c-surface"]),
    parseTriplet(tokens["--c-surface-hover"]),
  ];
  const tintFills: readonly Rgb[] = [
    parseTriplet(tokens["--c-ok"]),
    parseTriplet(tokens["--c-danger"]),
    parseTriplet(tokens["--c-accent"]),
  ];
  const backgrounds: Rgb[] = [...surfaces];
  for (const surfaceRgb of surfaces) {
    for (const fill of tintFills) {
      const mix = (i: 0 | 1 | 2): number =>
        fill[i] * CODE_TINT_ALPHA + surfaceRgb[i] * (1 - CODE_TINT_ALPHA);
      backgrounds.push([mix(0), mix(1), mix(2)]);
    }
  }
  return backgrounds;
}

function worstBackground(fg: Rgb, backgrounds: readonly Rgb[]): Rgb {
  let worst = backgrounds[0];
  let worstRatio = contrastRatio(fg, worst);
  for (let i = 1; i < backgrounds.length; i += 1) {
    const ratio = contrastRatio(fg, backgrounds[i]);
    if (ratio < worstRatio) {
      worst = backgrounds[i];
      worstRatio = ratio;
    }
  }
  return worst;
}

function meetsAllBackgrounds(fg: Rgb, backgrounds: readonly Rgb[], minimum: number): boolean {
  return backgrounds.every((bg) => contrastRatio(fg, bg) >= minimum);
}

/**
 * Fits a syntax color override to `SYNTAX_MIN` against all 12 code backgrounds,
 * falling back to `fallback` (the already-guarded derived syntax RGB) if the
 * requested hue cannot satisfy all 12 backgrounds.
 */
export function fitSyntaxColor(
  candidate: Rgb,
  codeBackgrounds: readonly Rgb[],
  appearance: Appearance,
  fallback: Rgb,
): Rgb {
  if (meetsAllBackgrounds(candidate, codeBackgrounds, SYNTAX_MIN)) return candidate;
  const direct = ensureContrast(candidate, worstBackground(candidate, codeBackgrounds), SYNTAX_MIN);
  if (direct.ok && meetsAllBackgrounds(direct.color, codeBackgrounds, SYNTAX_MIN)) {
    return direct.color;
  }
  const lch = rgbToOklch(candidate);
  const targetL = appearance === "dark" ? 0.8 : 0.45;
  const shifted = oklchToRgb(clampToGamut({ l: targetL, c: lch.c, h: lch.h }));
  const retried = ensureContrast(shifted, worstBackground(shifted, codeBackgrounds), SYNTAX_MIN);
  if (retried.ok && meetsAllBackgrounds(retried.color, codeBackgrounds, SYNTAX_MIN)) {
    return retried.color;
  }
  return fallback;
}

function buildDeriveInputs(colors: ThemeColors): DeriveInputs {
  return {
    base: colors.base,
    accent: colors.accent,
    contrast: colors.contrast ?? SHIPPED_CONTRAST,
    ...(colors.ok === undefined ? {} : { ok: colors.ok }),
    ...(colors.warn === undefined ? {} : { warn: colors.warn }),
    ...(colors.danger === undefined ? {} : { danger: colors.danger }),
    ...(colors.info === undefined ? {} : { info: colors.info }),
    ...(colors.text === undefined ? {} : { text: colors.text }),
    ...(colors.textMuted === undefined ? {} : { textMuted: colors.textMuted }),
  };
}

/**
 * Normalizes a validated `GitPulseTheme` at ingress:
 * 1. Clears explicitly defined status colors (`ok`, `warn`, `danger`, `info`)
 *    by at least 30 degrees from vibrant accents and fits them to `TEXT_MIN`.
 * 2. Verifies the resulting palette through `deriveTokens()`, returning
 *    structured `ThemeError` entries if derivation fails.
 * 3. Fits `syntax` overrides to `SYNTAX_MIN` (4.55:1) against all 12 derived
 *    code backgrounds and `ansi` overrides to `TEXT_MIN` (4.5:1) against the
 *    base surface (`--c-bg`).
 */
export function normalizeCustomTheme(theme: GitPulseTheme): ThemeNormalization {
  const baseRgb = parseHex(theme.colors.base);
  const accentRgb = parseHex(theme.colors.accent);
  if (!baseRgb || !accentRgb) {
    const errors: ThemeError[] = [];
    if (!baseRgb) errors.push({ path: "colors.base", message: "must be a #rgb or #rrggbb hex color" });
    if (!accentRgb) errors.push({ path: "colors.accent", message: "must be a #rgb or #rrggbb hex color" });
    return { ok: false, errors };
  }

  const adjustedPaths: string[] = [];
  const accentOklch = rgbToOklch(accentRgb);
  let colorsChanged = false;
  const nextColors: { -readonly [K in keyof ThemeColors]: ThemeColors[K] } = { ...theme.colors };

  for (const role of STATUS_ROLES) {
    const rawHex = theme.colors[role];
    if (rawHex === undefined) continue;
    const rgb = parseHex(rawHex);
    if (!rgb) continue;
    const statusOklch = rgbToOklch(rgb);
    const hueCleared =
      accentOklch.c < ACHROMATIC_ACCENT_CHROMA ||
      Math.abs(signedHueDistance(accentOklch.h, statusOklch.h)) >= MIN_STATUS_ACCENT_SEPARATION;
    const readable = contrastRatio(rgb, baseRgb) >= TEXT_MIN;
    if (hueCleared && readable) continue;
    const clearedHex = clearAndFitStatusColor(rgb, STATUS_HUES[role], accentOklch, baseRgb, theme.appearance);
    if (clearedHex !== rawHex) {
      nextColors[role] = clearedHex;
      colorsChanged = true;
      adjustedPaths.push(`colors.${role}`);
    }
  }

  const derived = deriveTokens(buildDeriveInputs(nextColors), theme.appearance);
  if (!derived.ok) {
    return {
      ok: false,
      errors: derived.failures.map((failure) => ({
        path: failure.key,
        message:
          failure.ratio === undefined
            ? failure.message
            : `${failure.message} (reached ${failure.ratio.toFixed(1)}:1 of ${failure.minimum}:1)`,
      })),
    };
  }

  let nextSyntax: Readonly<Partial<Record<ThemeSyntaxKey, string>>> | undefined = theme.syntax;
  if (theme.syntax) {
    const codeBackgrounds = codeBackgroundsFromTokens(derived.tokens);
    const updatedSyntax: Partial<Record<ThemeSyntaxKey, string>> = { ...theme.syntax };
    let syntaxChanged = false;
    for (const key of THEME_SYNTAX_KEYS) {
      const rawHex = theme.syntax[key];
      if (!rawHex) continue;
      const rgb = parseHex(rawHex);
      if (!rgb) continue;
      if (meetsAllBackgrounds(rgb, codeBackgrounds, SYNTAX_MIN)) continue;
      const syntaxTokenKey: SyntaxKey = `--c-syntax-${key}`;
      const fallbackRgb = parseRgbFunction(derived.syntax[syntaxTokenKey]) ?? parseTriplet(derived.tokens["--c-text"]);
      const fittedHex = formatHex(fitSyntaxColor(rgb, codeBackgrounds, theme.appearance, fallbackRgb));
      if (fittedHex !== rawHex) {
        updatedSyntax[key] = fittedHex;
        syntaxChanged = true;
        adjustedPaths.push(`syntax.${key}`);
      }
    }
    if (syntaxChanged) nextSyntax = updatedSyntax;
  }

  let nextAnsi: Readonly<Partial<Record<AnsiColorKey, string>>> | undefined = theme.ansi;
  if (theme.ansi) {
    const bgRgb = parseTriplet(derived.tokens["--c-bg"]);
    const fallbackTextRgb = parseTriplet(derived.tokens["--c-text"]);
    const updatedAnsi: Partial<Record<AnsiColorKey, string>> = { ...theme.ansi };
    let ansiChanged = false;
    for (const key of ANSI_COLOR_KEYS) {
      const rawHex = theme.ansi[key];
      if (!rawHex) continue;
      const rgb = parseHex(rawHex);
      if (!rgb) continue;
      if (contrastRatio(rgb, bgRgb) >= TEXT_MIN) continue;
      let fitted = fitReadableColor(rgb, bgRgb, theme.appearance);
      if (contrastRatio(fitted, bgRgb) < TEXT_MIN) {
        fitted = fallbackTextRgb;
      }
      const fittedHex = formatHex(fitted);
      if (fittedHex !== rawHex) {
        updatedAnsi[key] = fittedHex;
        ansiChanged = true;
        adjustedPaths.push(`ansi.${key}`);
      }
    }
    if (ansiChanged) nextAnsi = updatedAnsi;
  }

  const normalizedTheme: GitPulseTheme =
    colorsChanged || nextSyntax !== theme.syntax || nextAnsi !== theme.ansi
      ? {
          ...theme,
          colors: colorsChanged ? nextColors : theme.colors,
          ...(nextAnsi === undefined ? {} : { ansi: nextAnsi }),
          ...(nextSyntax === undefined ? {} : { syntax: nextSyntax }),
        }
      : theme;

  return { ok: true, theme: normalizedTheme, adjustedPaths };
}
