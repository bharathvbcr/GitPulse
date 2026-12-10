/**
 * Shared appearance validation, bounds, and theme-slot resolution.
 *
 * Single source of truth consumed by `apply.ts`, `themeFile.ts`, `presets.ts`,
 * and `settings/profiles.ts` so radius bounds (`RADIUS_SCALE_RANGE`), material
 * bounds, backdrop rules, and `customThemeByAppearance` precedence never drift.
 */
import type { Appearance } from "../color/derive";
import { formatHex, normalizeHue, parseHex } from "../color/oklch";
import { isBuiltinBackdrop, type BackdropId, type BuiltinBackdropId } from "./backdrops";
import { MAX_SAVED_THEMES, savedThemeKey } from "./savedThemes";
import { RADIUS_SCALE_RANGE, validateTheme, type GitPulseTheme } from "./themeSchema";

export { RADIUS_SCALE_RANGE };

export type FieldLevel = "off" | "subtle" | "vivid";

export function isFieldLevel(value: unknown): value is FieldLevel {
  return value === "off" || value === "subtle" || value === "vivid";
}

export const FLOAT_BLUR_SHIPPED = 34;
export const FLOAT_BLUR_MAX = 40;
/** The wallpaper intensity slider's range. Never above 1: intensity only fades. */
export const WALLPAPER_INTENSITY_RANGE = { min: 0.1, max: 1 } as const;
export const MATERIAL_INTENSITY_RANGE = { min: 0, max: 1 } as const;
export const SHIPPED_RADIUS_SCALE = 1;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function finite(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

// --- strict validators (used by portable profile import) ---------------------

/** Strict validator for `radiusScale`: must be a finite number inside `RADIUS_SCALE_RANGE` ([0.5, 1.25]). */
export function validateRadiusScale(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  if (value < RADIUS_SCALE_RANGE.min || value > RADIUS_SCALE_RANGE.max) return null;
  return value;
}

/** Clamping sanitizer for stored `radiusScale` (`[0.5, 1.25]`). */
export function clampRadiusScale(value: unknown, fallback: number = SHIPPED_RADIUS_SCALE): number {
  return clamp(finite(value, fallback), RADIUS_SCALE_RANGE.min, RADIUS_SCALE_RANGE.max);
}

/** Strict validator for `floatBlur`: finite number in `[0, FLOAT_BLUR_MAX]`, rounded to an integer. */
export function validateFloatBlur(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  if (value < 0 || value > FLOAT_BLUR_MAX) return null;
  return Math.round(value);
}

/** Clamping sanitizer for stored `floatBlur` (`[0, FLOAT_BLUR_MAX]`). */
export function clampFloatBlur(value: unknown, fallback: number = FLOAT_BLUR_SHIPPED): number {
  return Math.round(clamp(finite(value, fallback), 0, FLOAT_BLUR_MAX));
}

/** Strict validator for `materialIntensity`: `{ dark, light }` with finite numbers in `[0, 1]`. */
export function validateMaterialIntensity(value: unknown): Readonly<Record<Appearance, number>> | null {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const record = value as Record<string, unknown>;
  const dark = record.dark;
  const light = record.light;
  if (
    typeof dark !== "number" ||
    !Number.isFinite(dark) ||
    dark < MATERIAL_INTENSITY_RANGE.min ||
    dark > MATERIAL_INTENSITY_RANGE.max
  ) {
    return null;
  }
  if (
    typeof light !== "number" ||
    !Number.isFinite(light) ||
    light < MATERIAL_INTENSITY_RANGE.min ||
    light > MATERIAL_INTENSITY_RANGE.max
  ) {
    return null;
  }
  return { dark, light };
}

/** Sanitizer for stored `materialIntensity`: accepts `{ dark, light }` or legacy single number. */
export function sanitizeMaterialIntensity(value: unknown): Readonly<Record<Appearance, number>> {
  if (typeof value === "object" && value !== null && !Array.isArray(value)) {
    const pair = value as Readonly<Record<string, unknown>>;
    return {
      light: clamp(finite(pair.light, 0), MATERIAL_INTENSITY_RANGE.min, MATERIAL_INTENSITY_RANGE.max),
      dark: clamp(finite(pair.dark, 0), MATERIAL_INTENSITY_RANGE.min, MATERIAL_INTENSITY_RANGE.max),
    };
  }
  const single = clamp(finite(value, 0), MATERIAL_INTENSITY_RANGE.min, MATERIAL_INTENSITY_RANGE.max);
  return { light: single, dark: single };
}

/** Strict validator for `wallpaperIntensity`: finite number in `[0.1, 1]`. */
export function validateWallpaperIntensity(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  if (value < WALLPAPER_INTENSITY_RANGE.min || value > WALLPAPER_INTENSITY_RANGE.max) return null;
  return value;
}

/** Clamping sanitizer for stored `wallpaperIntensity` (`[0.1, 1]`). */
export function clampWallpaperIntensity(value: unknown, fallback = 1): number {
  return clamp(finite(value, fallback), WALLPAPER_INTENSITY_RANGE.min, WALLPAPER_INTENSITY_RANGE.max);
}

/** Strict validator for `fieldHue`: finite number normalized to `[0, 360)`. */
export function validateFieldHue(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isFinite(value)) return null;
  return normalizeHue(value);
}

/** Portable backdrop choices: `"none"` or a built-in SVG backdrop. `"custom"` stays in IndexedDB. */
export type PortableBackdropId = "none" | BuiltinBackdropId;

/** Strict validator for portable backdrops: rejects `"custom"` and unknown values. */
export function validatePortableBackdrop(value: unknown): PortableBackdropId | null {
  if (value === "none") return "none";
  if (isBuiltinBackdrop(value)) return value;
  return null;
}

/** Strict validator for `customAccent`: `""` or a canonical `#rrggbb` hex string. */
export function validateCustomAccent(value: unknown): string | null {
  if (value === "") return "";
  const parsed = typeof value === "string" ? parseHex(value) : null;
  return parsed ? formatHex(parsed) : null;
}

// --- theme slot validation and resolution ------------------------------------

/** Validates a single theme slot (`null` or a valid `GitPulseTheme`, optionally matching `expectedAppearance`). */
export function validateThemeSlot(
  value: unknown,
  expectedAppearance?: Appearance,
): { readonly ok: true; readonly theme: GitPulseTheme | null } | { readonly ok: false } {
  if (value === null) return { ok: true, theme: null };
  const checked = validateTheme(value);
  if (!checked.ok) return { ok: false };
  if (expectedAppearance !== undefined && checked.theme.appearance !== expectedAppearance) {
    return { ok: false };
  }
  return { ok: true, theme: checked.theme };
}

/** Validates an array of saved themes with `validateTheme`, deduplicating and capping at `MAX_SAVED_THEMES`. */
export function validateSavedThemesList(
  value: unknown,
):
  | { readonly ok: true; readonly themes: readonly GitPulseTheme[]; readonly droppedCount: number }
  | { readonly ok: false } {
  if (!Array.isArray(value)) return { ok: false };
  const out: GitPulseTheme[] = [];
  const seen = new Set<string>();
  let droppedCount = 0;
  for (const item of value) {
    const checked = validateTheme(item);
    if (!checked.ok) {
      droppedCount += 1;
      continue;
    }
    const key = savedThemeKey(checked.theme);
    if (seen.has(key) || out.length >= MAX_SAVED_THEMES) {
      droppedCount += 1;
      continue;
    }
    seen.add(key);
    out.push(checked.theme);
  }
  return { ok: true, themes: out, droppedCount };
}

/** Sanitizes stored `customTheme` and `customThemeByAppearance` via `validateTheme`. */
export function normalizeCustomThemeSlots(
  rawSingle: unknown,
  rawByAppearance: unknown,
): {
  readonly customTheme: GitPulseTheme | null;
  readonly customThemeByAppearance: Readonly<Record<Appearance, GitPulseTheme | null>>;
} {
  const singleSlot = rawSingle === undefined ? { ok: true as const, theme: null } : validateThemeSlot(rawSingle);
  const singleTheme = singleSlot.ok ? singleSlot.theme : null;
  const rawByApp =
    typeof rawByAppearance === "object" && rawByAppearance !== null && !Array.isArray(rawByAppearance)
      ? (rawByAppearance as Readonly<Record<string, unknown>>)
      : {};
  const darkSlot = rawByApp.dark === undefined ? { ok: true as const, theme: null } : validateThemeSlot(rawByApp.dark, "dark");
  const lightSlot = rawByApp.light === undefined ? { ok: true as const, theme: null } : validateThemeSlot(rawByApp.light, "light");
  const darkTheme = darkSlot.ok ? darkSlot.theme : null;
  const lightTheme = lightSlot.ok ? lightSlot.theme : null;
  return {
    customTheme: singleTheme,
    customThemeByAppearance: {
      dark: darkTheme ?? (singleTheme?.appearance === "dark" ? singleTheme : null),
      light: lightTheme ?? (singleTheme?.appearance === "light" ? singleTheme : null),
    },
  };
}

/** Returns a new per-appearance theme map with `theme` placed in its appearance slot. */
export function withThemeForAppearance(
  theme: GitPulseTheme,
  current?: Readonly<Record<Appearance, GitPulseTheme | null>>,
): Readonly<Record<Appearance, GitPulseTheme | null>> {
  return {
    dark: current?.dark ?? null,
    light: current?.light ?? null,
    [theme.appearance]: theme,
  };
}

export interface ThemeSlotSource {
  readonly customTheme: GitPulseTheme | null;
  readonly customThemeByAppearance?: Readonly<Record<Appearance, GitPulseTheme | null>>;
}

/**
 * Resolves the active custom theme for `appearance` with canonical precedence:
 * 1. `customThemeByAppearance[appearance]` (matching `appearance`)
 * 2. `customTheme` (matching `appearance`)
 * 3. Highest-priority enabled Mod theme matching `appearance` (if provided)
 */
export function resolveActiveCustomTheme(
  prefs: ThemeSlotSource,
  appearance: Appearance,
  modThemes?: readonly GitPulseTheme[],
): GitPulseTheme | null {
  const pairSlot = prefs.customThemeByAppearance?.[appearance] ?? null;
  if (pairSlot !== null && pairSlot.appearance === appearance) return pairSlot;
  if (prefs.customTheme !== null && prefs.customTheme.appearance === appearance) {
    return prefs.customTheme;
  }
  if (modThemes && modThemes.length > 0) {
    for (let i = modThemes.length - 1; i >= 0; i -= 1) {
      if (modThemes[i].appearance === appearance) return modThemes[i];
    }
  }
  return null;
}

/** Whether a backdrop id is safe to include in a portable profile document. */
export function isPortableBackdrop(backdrop: BackdropId): backdrop is PortableBackdropId {
  return backdrop !== "custom";
}
