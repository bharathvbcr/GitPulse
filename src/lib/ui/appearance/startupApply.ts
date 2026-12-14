/**
 * Lightweight startup preferences, sanitizers, and CSS variable application for
 * Settings -> Appearance.
 *
 * Keeps the default first-paint path free of heavy appearance modules
 * (`apply.ts`, `backdrops.ts`, `presets.ts`, `themeFile.ts`, `vscodeTheme.ts`,
 * `themeSchema.ts`, `materialModel.ts`, `wallpaperStore.ts`, `wallpaperMotion.ts`).
 *
 * When a user has persisted a custom theme, custom accent, non-zero material
 * intensity, or a wallpaper/backdrop, this module dynamically loads the full
 * `./apply` (and `./wallpaperStore` / `./wallpaperMotion` when a backdrop is
 * active) and hands off the subscription seamlessly.
 */
import { derived, type Readable } from "svelte/store";
import { isDensity } from "./density";
import { DEFAULT_ACCENT, isAccentId, applyAccent, setAccentOverride } from "../accents";
import type { Appearance } from "../color/derive";
import { setUserTransparencyReduced } from "../transparencyPreference";
import { DEFAULT_MONO_STACK, DEFAULT_UI_STACK, fontStack, normalizeFamily } from "./fonts";
import { isBackdropId } from "./backdropIds";
import {
  DEFAULT_BRAND_LOGO_PALETTE,
  DEFAULT_BRAND_LOGO_STYLE,
  brandGradientCss,
  isBrandLogoPalette,
  isBrandLogoStyle,
} from "./brandLogo";
import type { GitPulseTheme } from "./themeSchema";
import type { AppearancePrefs, AppearanceTarget, FieldLevel } from "./apply";

export type { AppearancePrefs, AppearanceTarget, FieldLevel };

export function isFieldLevel(value: unknown): value is FieldLevel {
  return value === "off" || value === "subtle" || value === "vivid";
}

export const FLOAT_BLUR_SHIPPED = 34;
export const WALLPAPER_INTENSITY_RANGE = { min: 0.1, max: 1 } as const;
export const FLOAT_BLUR_MAX = 40;
export const SHIPPED_RADIUS_SCALE = 1;
const RADIUS_SCALE_MIN = 0.5;
const RADIUS_SCALE_MAX = 1.25;
const FIELD_GAIN: Readonly<Record<FieldLevel, number>> = { off: 0, subtle: 0.5, vivid: 1 };

export const APPEARANCE_DEFAULTS: AppearancePrefs = {
  accent: DEFAULT_ACCENT,
  customAccent: "",
  customTheme: null,
  customThemeByAppearance: { dark: null, light: null },
  fontUi: "",
  fontMono: "",
  density: "comfortable",
  radiusScale: SHIPPED_RADIUS_SCALE,
  materialIntensity: { light: 0, dark: 0 },
  floatBlur: FLOAT_BLUR_SHIPPED,
  fieldLevel: "vivid",
  fieldHue: 0,
  reduceTransparency: false,
  backdrop: "none",
  wallpaperIntensity: 1,
  wallpaperMotion: false,
  savedThemes: [],
  logoStyle: DEFAULT_BRAND_LOGO_STYLE,
  logoPalette: DEFAULT_BRAND_LOGO_PALETTE,
};

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function finite(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function normalizeHue(degrees: number): number {
  const wrapped = degrees % 360;
  return wrapped < 0 ? wrapped + 360 : wrapped;
}

const HEX_COLOR = /^#([0-9a-f]{6})$/i;
function normalizeHexColor(value: unknown): string {
  if (typeof value !== "string") return "";
  const trimmed = value.trim();
  const match = HEX_COLOR.exec(trimmed);
  return match ? `#${match[1].toLowerCase()}` : "";
}

function readIntensity(value: unknown): Readonly<Record<Appearance, number>> {
  if (typeof value === "object" && value !== null) {
    const pair = value as Readonly<Record<string, unknown>>;
    return { light: clamp(finite(pair.light, 0), 0, 1), dark: clamp(finite(pair.dark, 0), 0, 1) };
  }
  const single = clamp(finite(value, 0), 0, 1);
  return { light: single, dark: single };
}

function isThemeShape(value: unknown): value is GitPulseTheme {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const obj = value as Record<string, unknown>;
  return (
    typeof obj.name === "string" &&
    (obj.appearance === "dark" || obj.appearance === "light") &&
    typeof obj.colors === "object" &&
    obj.colors !== null
  );
}

/** Lightweight startup sanitizer matching `sanitizeAppearance` without pulling `themeSchema`/`backdrops`. */
export function sanitizeStartupAppearance(raw: Readonly<Record<string, unknown>>): AppearancePrefs {
  const fontUi = normalizeFamily(raw.fontUi);
  const fontMono = normalizeFamily(raw.fontMono);
  const singleTheme = isThemeShape(raw.customTheme) ? raw.customTheme : null;
  const rawByApp =
    typeof raw.customThemeByAppearance === "object" && raw.customThemeByAppearance !== null
      ? (raw.customThemeByAppearance as Readonly<Record<string, unknown>>)
      : {};
  const darkTheme = isThemeShape(rawByApp.dark) ? rawByApp.dark : null;
  const lightTheme = isThemeShape(rawByApp.light) ? rawByApp.light : null;
  const customThemeByAppearance: Record<Appearance, GitPulseTheme | null> = {
    dark: darkTheme?.appearance === "dark" ? darkTheme : singleTheme?.appearance === "dark" ? singleTheme : null,
    light: lightTheme?.appearance === "light" ? lightTheme : singleTheme?.appearance === "light" ? singleTheme : null,
  };
  const savedThemes = Array.isArray(raw.savedThemes)
    ? raw.savedThemes.filter(isThemeShape).slice(0, 24)
    : [];
  return {
    accent: isAccentId(raw.accent) ? raw.accent : APPEARANCE_DEFAULTS.accent,
    customAccent: normalizeHexColor(raw.customAccent),
    customTheme: singleTheme,
    customThemeByAppearance,
    fontUi: fontUi ?? "",
    fontMono: fontMono ?? "",
    density: isDensity(raw.density) ? raw.density : APPEARANCE_DEFAULTS.density,
    radiusScale: clamp(finite(raw.radiusScale, SHIPPED_RADIUS_SCALE), RADIUS_SCALE_MIN, RADIUS_SCALE_MAX),
    materialIntensity: readIntensity(raw.materialIntensity),
    floatBlur: Math.round(clamp(finite(raw.floatBlur, FLOAT_BLUR_SHIPPED), 0, FLOAT_BLUR_MAX)),
    fieldLevel: isFieldLevel(raw.fieldLevel) ? raw.fieldLevel : APPEARANCE_DEFAULTS.fieldLevel,
    fieldHue: normalizeHue(finite(raw.fieldHue, 0)),
    reduceTransparency: raw.reduceTransparency === true,
    backdrop: isBackdropId(raw.backdrop) ? raw.backdrop : APPEARANCE_DEFAULTS.backdrop,
    wallpaperIntensity: clamp(
      finite(raw.wallpaperIntensity, APPEARANCE_DEFAULTS.wallpaperIntensity),
      WALLPAPER_INTENSITY_RANGE.min,
      WALLPAPER_INTENSITY_RANGE.max,
    ),
    wallpaperMotion: raw.wallpaperMotion === true,
    savedThemes,
    logoStyle: isBrandLogoStyle(raw.logoStyle) ? raw.logoStyle : APPEARANCE_DEFAULTS.logoStyle,
    logoPalette: isBrandLogoPalette(raw.logoPalette)
      ? raw.logoPalette
      : APPEARANCE_DEFAULTS.logoPalette,
  };
}

function needsFullAppearanceEngine(prefs: AppearancePrefs, theme: Appearance): boolean {
  const activeTheme = prefs.customThemeByAppearance?.[theme] ?? prefs.customTheme;
  if (activeTheme !== null) return true;
  if (prefs.customAccent !== "") return true;
  if (prefs.backdrop !== "none") return true;
  if (prefs.fieldHue !== 0) return true;
  if ((prefs.materialIntensity[theme] ?? 0) > 0) return true;
  return false;
}

function applyFastStartupCss(
  prefs: AppearancePrefs,
  theme: Appearance,
  nativeMaterial: boolean,
  target: AppearanceTarget,
): void {
  setAccentOverride(null);

  if (prefs.fontUi) target.style.setProperty("--gp-font-ui", fontStack(prefs.fontUi, DEFAULT_UI_STACK));
  else target.style.removeProperty("--gp-font-ui");

  if (prefs.fontMono) target.style.setProperty("--gp-font-mono", fontStack(prefs.fontMono, DEFAULT_MONO_STACK));
  else target.style.removeProperty("--gp-font-mono");

  if (prefs.radiusScale !== SHIPPED_RADIUS_SCALE) {
    target.style.setProperty("--gp-radius-scale", String(prefs.radiusScale));
  } else {
    target.style.removeProperty("--gp-radius-scale");
  }

  const brandGradient = brandGradientCss(prefs.logoPalette, theme);
  if (brandGradient !== null) target.style.setProperty("--brand-gradient", brandGradient);
  else target.style.removeProperty("--brand-gradient");

  if (nativeMaterial) {
    if (prefs.floatBlur !== FLOAT_BLUR_SHIPPED) {
      target.style.setProperty("--gp-float-blur", `${prefs.floatBlur}px`);
    } else {
      target.style.removeProperty("--gp-float-blur");
    }
    if (prefs.floatBlur === 0) target.setAttribute("data-float-blur", "off");
    else target.removeAttribute("data-float-blur");

    const gain = FIELD_GAIN[prefs.fieldLevel];
    if (gain !== 1) target.style.setProperty("--mac-field-gain", String(gain));
    else target.style.removeProperty("--mac-field-gain");
  } else {
    target.style.removeProperty("--gp-float-blur");
    target.removeAttribute("data-float-blur");
    target.style.removeProperty("--mac-field-gain");
  }

  if (prefs.density === "comfortable") target.removeAttribute("data-density");
  else target.setAttribute("data-density", prefs.density);

  applyAccent(prefs.accent, theme, target);
  setUserTransparencyReduced(nativeMaterial && prefs.reduceTransparency);
}

export interface StartupAppearanceSources {
  readonly prefs: Readable<AppearancePrefs>;
  readonly theme: Readable<Appearance>;
  readonly platform: Readable<{ readonly native_material: boolean; readonly os?: string }>;
  readonly pulse: Readable<unknown>;
  readonly startPulse: () => void | (() => void);
  readonly target?: AppearanceTarget | null;
}

/**
 * Installs lightweight CSS variable synchronization at startup, upgrading to
 * the full appearance engine (`apply.ts`) and wallpaper runtime
 * (`wallpaperStore.ts` + `wallpaperMotion.ts`) only when non-default theme,
 * custom accent, material intensity, or wallpaper preferences are active.
 */
export function installStartupAppearance(sources: StartupAppearanceSources): () => void {
  const target = sources.target ?? (typeof document === "undefined" ? null : document.documentElement);
  if (!target) return () => {};

  let disposed = false;
  let fullStop: (() => void) | null = null;
  let fullLoading = false;
  let wallpaperMotionStop: (() => void) | null = null;
  let wallpaperMotionLoading = false;

  const ensureFullAppearance = () => {
    if (fullLoading || fullStop || disposed) return;
    fullLoading = true;
    void Promise.all([import("./apply"), import("./wallpaperStore")])
      .then(([{ installAppearance }, { customWallpaper }]) => {
        if (disposed) return;
        fullStop = installAppearance({
          prefs: sources.prefs,
          theme: sources.theme,
          platform: sources.platform,
          customBackdrop: customWallpaper,
          target,
        });
      })
      .catch(() => {
        fullLoading = false;
      });
  };

  const ensureWallpaperMotion = () => {
    if (wallpaperMotionLoading || wallpaperMotionStop || disposed) return;
    wallpaperMotionLoading = true;
    void Promise.all([import("./wallpaperMotion"), import("./wallpaperStore")])
      .then(([{ installWallpaperMotion }, { customWallpaper }]) => {
        if (disposed) return;
        wallpaperMotionStop = installWallpaperMotion({
          prefs: sources.prefs as unknown as Parameters<typeof installWallpaperMotion>[0]["prefs"],
          platform: sources.platform as Parameters<typeof installWallpaperMotion>[0]["platform"],
          custom: customWallpaper,
          pulse: sources.pulse as Parameters<typeof installWallpaperMotion>[0]["pulse"],
          startPulse: () => {
            const stop = sources.startPulse();
            return typeof stop === "function" ? stop : () => {};
          },
        });
      })
      .catch(() => {
        wallpaperMotionLoading = false;
      });
  };

  const combined = derived(
    [sources.prefs, sources.theme, sources.platform],
    ([prefs, theme, platform]) => ({
      prefs,
      theme,
      nativeMaterial: platform.native_material,
    }),
  );

  const unsub = combined.subscribe(({ prefs, theme, nativeMaterial }) => {
    if (prefs.backdrop !== "none") {
      ensureWallpaperMotion();
    }
    if (fullStop) return;
    if (needsFullAppearanceEngine(prefs, theme)) {
      ensureFullAppearance();
    }
    applyFastStartupCss(prefs, theme, nativeMaterial, target);
  });

  return () => {
    disposed = true;
    unsub();
    fullStop?.();
    wallpaperMotionStop?.();
  };
}
