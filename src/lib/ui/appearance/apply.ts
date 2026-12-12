/**
 * Settings -> Appearance, turned into CSS (design language §11).
 *
 * `planAppearance` is pure: preferences and the live theme and host capability
 * in, a plan out (inline custom properties to set, ones to remove, attributes to
 * stamp, the accent override, and the notices the reader is owed). The DOM write
 * is a thin wrapper, and `installAppearance` is the one subscription that keeps
 * the document in step with the stores. Vitest never runs `$effect`, so this is
 * where the mapping is pinned.
 *
 * Two rules shape everything here:
 * - Only INPUT hooks are written inline (`--gp-material`, `--gp-float-blur`,
 *   `--gp-font-ui`, `--gp-radius-scale` ...). The OUTPUT variables the system's
 *   Reduce Transparency blocks redeclare (`--mac-fill-*`, the float filter) stay
 *   in app.css, computed from those inputs. An inline value for an output would
 *   beat the accessibility override on the same element; an input cannot.
 * - Colours go through the contrast guard (`color/derive.ts` over
 *   `color/guard.ts`) and never around it. A colour the guard moved is reported;
 *   one it refuses is replaced by the nearest preset and reported.
 */
import { derived, writable, type Readable } from "svelte/store";
import { isDensity, type Density } from "./density";
import {
  ACCENTS,
  DEFAULT_ACCENT,
  accentFor,
  isAccentId,
  applyAccent,
  setAccentOverride,
  type AccentId,
} from "../accents";
import {
  CODE_TINT_ALPHA,
  SHIPPED_BASE_HEX,
  SHIPPED_CONTRAST,
  SYNTAX_KEYS,
  TOKEN_KEYS,
  deriveTokens,
  type Appearance,
  type DeriveInputs,
  type GuardReportEntry,
  type SyntaxKey,
  type TokenKey,
} from "../color/derive";
import { TEXT_MIN, ensureContrast } from "../color/guard";
import {
  clampToGamut,
  contrastRatio,
  formatHex,
  formatTriplet,
  normalizeHue,
  oklchToRgb,
  parseHex,
  rgbToOklch,
  type Rgb,
} from "../color/oklch";
import { setUserTransparencyReduced } from "../transparencyPreference";
import { DEFAULT_MONO_STACK, DEFAULT_UI_STACK, fontStack, normalizeFamily } from "./fonts";
import {
  INTENSITY_STEP,
  TRANSLUCENT_STATUS_KEYS,
  derivedPalette,
  derivedTranslucentRoles,
  grounds,
  measureFloor,
  over,
  shippedPalette,
  type TranslucentStatusKey,
} from "./materialModel";
import { ANSI_COLOR_KEYS, RADIUS_SCALE_RANGE, THEME_SYNTAX_KEYS, validateTheme, type AnsiColorKey, type GitPulseTheme } from "./themeSchema";
import { backdropCssValue, builtinBackdropUrl, isBackdropId, isBuiltinBackdrop, type BackdropId } from "./backdrops";
import {
  DEFAULT_BRAND_LOGO_PALETTE,
  DEFAULT_BRAND_LOGO_STYLE,
  brandGradientCss,
  isBrandLogoPalette,
  isBrandLogoStyle,
  type BrandLogoPalette,
  type BrandLogoStyle,
} from "./brandLogo";
import { readSavedThemes } from "./savedThemes";

export type FieldLevel = "off" | "subtle" | "vivid";
export function isFieldLevel(value: unknown): value is FieldLevel {
  return value === "off" || value === "subtle" || value === "vivid";
}

/** The part of the interface preferences this module reads. */
export interface AppearancePrefs {
  /** The preset accent. Ignored while `customAccent` or an imported theme says otherwise. */
  readonly accent: AccentId;
  /** `#rrggbb`, or `""` for "use the preset". */
  readonly customAccent: string;
  /** An imported theme; kept for backward compatibility with single-slot callers. */
  readonly customTheme: GitPulseTheme | null;
  /** Per-appearance custom themes so System Auto keeps custom themes in both modes. */
  readonly customThemeByAppearance?: Readonly<Record<Appearance, GitPulseTheme | null>>;
  /** A local family name, or `""` for the system font. */
  readonly fontUi: string;
  readonly fontMono: string;
  readonly density: Density;
  /** Multiplies the radius ladder; 1 is the shipped shape. */
  readonly radiusScale: number;
  /**
   * 0 = the shipped alphas, 1 = opaque, stored per appearance so dragging light
   * up to its floor leaves dark alone. Each is held to its own measured floor while it draws.
   */
  readonly materialIntensity: Readonly<Record<Appearance, number>>;
  /** Float blur radius in px. 0 means `backdrop-filter: none`. */
  readonly floatBlur: number;
  readonly fieldLevel: FieldLevel;
  /** Degrees the four background-field hues rotate together. */
  readonly fieldHue: number;
  /** The reader's one-way "Transparency: reduced" choice. */
  readonly reduceTransparency: boolean;
  /**
   * The wallpaper under the window material: none, a built-in picture, or the
   * reader's own image (stored apart from these preferences; see wallpaperStore.ts).
   */
  readonly backdrop: BackdropId;
  /**
   * How strongly the wallpaper shows, 0.1..1 (`WALLPAPER_INTENSITY_RANGE`). Below 1 the picture
   * (still or moving) is faded toward the theme's ground colour; 1 writes nothing.
   */
  readonly wallpaperIntensity: number;
  /**
   * Whether a wallpaper that can move may: the built-ins drift and glint, a
   * video plays. Only while the host has room for it (wallpaperMotion.ts).
   */
  readonly wallpaperMotion: boolean;
  /** The reader's theme shelf. `customTheme` is the applied one; these are the ones kept. */
  readonly savedThemes: readonly GitPulseTheme[];
  /** Brand mark geometry rendered by `<Logo>`. */
  readonly logoStyle: BrandLogoStyle;
  /** Brand mark palette and `--brand-gradient` selection. */
  readonly logoPalette: BrandLogoPalette;
}

export const FLOAT_BLUR_SHIPPED = 34;
/** The wallpaper intensity slider's range. Never above 1: intensity only fades. */
export const WALLPAPER_INTENSITY_RANGE = { min: 0.1, max: 1 } as const;
export const FLOAT_BLUR_MAX = 40;
export const SHIPPED_RADIUS_SCALE = 1;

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

/** Level -> fraction of the theme's shipped field gain. Never above shipped (§11). */
export const FIELD_GAIN: Readonly<Record<FieldLevel, number>> = { off: 0, subtle: 0.5, vivid: 1 };

/** The hue field app.css ships per appearance. `apply.test.ts` pins it to the stylesheet. */
export const SHIPPED_FIELD: Readonly<
  Record<Appearance, { readonly hues: readonly [Rgb, Rgb, Rgb, Rgb]; readonly gain: number }>
> = {
  dark: {
    hues: [
      [52, 78, 200],
      [12, 150, 170],
      [110, 66, 210],
      [180, 50, 130],
    ],
    gain: 1,
  },
  light: {
    hues: [
      [120, 152, 255],
      [46, 196, 214],
      [168, 136, 252],
      [240, 122, 186],
    ],
    gain: 0.5,
  },
};

/** Lowest material intensity each appearance may draw at, measured by `materialModel.ts`. */
export const MATERIAL_FLOOR: Readonly<Record<Appearance, number>> = {
  dark: measureFloor("dark").floor,
  light: measureFloor("light").floor,
};

export const CORNER_STYLES = [
  { id: "sharp", label: "Sharp", scale: 0.5 },
  { id: "soft", label: "Soft", scale: 1 },
  { id: "round", label: "Round", scale: 1.25 },
] as const;

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

function finite(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

/** A stored theme is untrusted input like an imported one: it goes through the validator again. */
function readTheme(value: unknown): GitPulseTheme | null {
  if (value === null || value === undefined) return null;
  const checked = validateTheme(value);
  return checked.ok ? checked.theme : null;
}

/** A stored intensity: the per-appearance pair, or the single number older builds wrote (it seeds both). */
function readIntensity(value: unknown): Readonly<Record<Appearance, number>> {
  if (typeof value === "object" && value !== null) {
    const pair = value as Readonly<Record<string, unknown>>;
    return { light: clamp(finite(pair.light, 0), 0, 1), dark: clamp(finite(pair.dark, 0), 0, 1) };
  }
  const single = clamp(finite(value, 0), 0, 1);
  return { light: single, dark: single };
}

/** Reads stored appearance preferences; anything unrecognised becomes its default. */
export function sanitizeAppearance(raw: Readonly<Record<string, unknown>>): AppearancePrefs {
  const custom = typeof raw.customAccent === "string" ? parseHex(raw.customAccent) : null;
  const fontUi = normalizeFamily(raw.fontUi);
  const fontMono = normalizeFamily(raw.fontMono);
  const singleTheme = readTheme(raw.customTheme);
  const rawByApp =
    typeof raw.customThemeByAppearance === "object" && raw.customThemeByAppearance !== null
      ? (raw.customThemeByAppearance as Readonly<Record<string, unknown>>)
      : {};
  const darkTheme = readTheme(rawByApp.dark);
  const lightTheme = readTheme(rawByApp.light);
  const customThemeByAppearance: Record<Appearance, GitPulseTheme | null> = {
    dark: darkTheme?.appearance === "dark" ? darkTheme : singleTheme?.appearance === "dark" ? singleTheme : null,
    light: lightTheme?.appearance === "light" ? lightTheme : singleTheme?.appearance === "light" ? singleTheme : null,
  };
  return {
    accent: isAccentId(raw.accent) ? raw.accent : APPEARANCE_DEFAULTS.accent,
    customAccent: custom ? formatHex(custom) : "",
    customTheme: singleTheme,
    customThemeByAppearance,
    fontUi: fontUi ?? "",
    fontMono: fontMono ?? "",
    density: isDensity(raw.density) ? raw.density : APPEARANCE_DEFAULTS.density,
    radiusScale: clamp(
      finite(raw.radiusScale, SHIPPED_RADIUS_SCALE),
      RADIUS_SCALE_RANGE.min,
      RADIUS_SCALE_RANGE.max,
    ),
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
    savedThemes: readSavedThemes(raw.savedThemes),
    logoStyle: isBrandLogoStyle(raw.logoStyle) ? raw.logoStyle : APPEARANCE_DEFAULTS.logoStyle,
    logoPalette: isBrandLogoPalette(raw.logoPalette)
      ? raw.logoPalette
      : APPEARANCE_DEFAULTS.logoPalette,
  };
}

// --- accent -----------------------------------------------------------------

export type AccentOutcome =
  /** A preset in force; the stylesheet or `applyAccent` owns it. */
  | { readonly status: "preset"; readonly resolved: string }
  /** A custom colour that already met the guard. */
  | { readonly status: "passes"; readonly requested: string; readonly resolved: string; readonly ratio: number }
  /** A custom colour the guard moved to reach the minimum. */
  | { readonly status: "adjusted"; readonly requested: string; readonly resolved: string; readonly ratio: number }
  /** A colour the guard refused; the nearest preset is used instead. */
  | { readonly status: "snapped"; readonly requested: string; readonly resolved: string; readonly preset: AccentId };

export function presetHex(id: AccentId, appearance: Appearance): string {
  return formatHex(accentFor(id).rgb[appearance]);
}

/** The preset whose OKLCH position is nearest `hex`. */
export function nearestPreset(hex: string, appearance: Appearance): AccentId {
  const target = parseHex(hex);
  if (!target) return DEFAULT_ACCENT;
  const want = rgbToOklch(target);
  let best: AccentId = DEFAULT_ACCENT;
  let bestDistance = Number.POSITIVE_INFINITY;
  for (const accent of ACCENTS) {
    const have = rgbToOklch(accent.rgb[appearance]);
    const hueDelta = Math.min(Math.abs(have.h - want.h), 360 - Math.abs(have.h - want.h)) / 360;
    const distance = (have.l - want.l) ** 2 + (have.c - want.c) ** 2 * 4 + hueDelta ** 2;
    if (distance < bestDistance) {
      best = accent.id;
      bestDistance = distance;
    }
  }
  return best;
}

function accentEntry(report: readonly GuardReportEntry[]): GuardReportEntry | undefined {
  return report.find((entry) => entry.key === "--c-accent");
}

/**
 * What the accent will be, and how it got there. Pure; the settings panel
 * renders this as its live "passes / adjusted / snapped" line.
 */
export function resolveAccent(
  prefs: Pick<AppearancePrefs, "accent" | "customAccent">,
  appearance: Appearance,
  base: string = SHIPPED_BASE_HEX[appearance],
  contrast: number = SHIPPED_CONTRAST,
): AccentOutcome {
  const requested = parseHex(prefs.customAccent);
  if (!requested) return { status: "preset", resolved: presetHex(prefs.accent, appearance) };
  const hex = formatHex(requested);
  const derivedPalette = deriveTokens({ base, accent: hex, contrast }, appearance);
  if (derivedPalette.ok) {
    const entry = accentEntry(derivedPalette.report);
    const resolvedTriplet = derivedPalette.tokens["--c-accent"];
    const resolved = formatHex(tripletChannels(resolvedTriplet));
    const ratio = entry?.ratio ?? 0;
    return entry?.adjusted
      ? { status: "adjusted", requested: hex, resolved, ratio }
      : { status: "passes", requested: hex, resolved, ratio };
  }
  const preset = nearestPreset(hex, appearance);
  return { status: "snapped", requested: hex, resolved: presetHex(preset, appearance), preset };
}

// --- field ------------------------------------------------------------------

function rotateHue(color: Rgb, degrees: number): Rgb {
  const lch = rgbToOklch(color);
  return oklchToRgb(clampToGamut({ l: lch.l, c: lch.c, h: normalizeHue(lch.h + degrees) }));
}

/** `hex` with its OKLCH hue turned by `degrees`; the input comes back untouched at 0. */
export function rotateHueHex(hex: string, degrees: number): string {
  const rgb = parseHex(hex);
  if (!rgb) return hex;
  return degrees === 0 ? formatHex(rgb) : formatHex(rotateHue(rgb, degrees));
}

// --- plan -------------------------------------------------------------------

export interface AppearanceNote {
  readonly id: string;
  readonly tone: "info" | "warn";
  readonly text: string;
}

export interface AppearancePlan {
  /** Inline custom properties to set. */
  readonly vars: Readonly<Record<string, string>>;
  /** Attributes to stamp (a string) or remove (null). */
  readonly attributes: Readonly<Record<string, string | null>>;
  /** `R G B` for `--c-accent`, or null to leave the accent to the preset. */
  readonly accentOverride: string | null;
  /** The reader's one-way transparency choice, forwarded to the bridge. */
  readonly transparencyReduced: boolean;
  /**
   * The lowest material intensity this window may draw at: measured over the
   * palette in force, so an applied theme gets its own floor rather than the
   * shipped one. The settings slider reads it too.
   */
  readonly materialFloor: number;
  readonly notes: readonly AppearanceNote[];
}

/** What the custom wallpaper store can say about the reader's own image. */
export type CustomBackdrop =
  | { readonly status: "ready"; readonly url: string }
  | { readonly status: "loading" | "none" | "unavailable" };

export interface AppearanceContext {
  readonly theme: Appearance;
  /** `HostProfile.native_material`: whether the glass tokens mean anything here. */
  readonly nativeMaterial: boolean;
  /** The reader's own wallpaper; only read while `backdrop` is `custom`. */
  readonly customBackdrop?: CustomBackdrop;
  /** Ordered theme layers from enabled Tier 1+ Mods (lowest to highest priority). */
  readonly modThemes?: readonly GitPulseTheme[];
}

function ansiVarName(key: AnsiColorKey): string {
  return `--gp-ansi-${key.replace(/[A-Z]/g, (m) => `-${m.toLowerCase()}`)}`;
}

/** Every inline property this module may set, so a plan can clear what it no longer sets. */
export const MANAGED_VARS: readonly string[] = [
  ...TOKEN_KEYS.filter((key) => key !== "--c-accent"),
  ...SYNTAX_KEYS,
  ...ANSI_COLOR_KEYS.map(ansiVarName),
  "--gp-font-ui",
  "--gp-font-mono",
  "--gp-radius-scale",
  "--gp-material",
  "--gp-float-blur",
  "--mac-hue-a",
  "--mac-hue-b",
  "--mac-hue-c",
  "--mac-hue-d",
  "--mac-hue-gain",
  "--gp-backdrop",
  "--gp-backdrop-dim",
  "--brand-gradient",
];

export const MANAGED_ATTRIBUTES: readonly string[] = [
  "data-density",
  "data-radius-scale",
  "data-float-blur",
  "data-backdrop",
  "data-backdrop-dim",
];

function themeInputs(theme: GitPulseTheme, accent: string): DeriveInputs {
  const { colors } = theme;
  return {
    base: colors.base,
    accent,
    contrast: colors.contrast ?? SHIPPED_CONTRAST,
    ...(colors.ok === undefined ? {} : { ok: colors.ok }),
    ...(colors.warn === undefined ? {} : { warn: colors.warn }),
    ...(colors.danger === undefined ? {} : { danger: colors.danger }),
    ...(colors.info === undefined ? {} : { info: colors.info }),
    ...(colors.text === undefined ? {} : { text: colors.text }),
    ...(colors.textMuted === undefined ? {} : { textMuted: colors.textMuted }),
  };
}

function tripletChannels(triplet: string): Rgb {
  const [r, g, b] = triplet.split(" ").map(Number);
  return [r, g, b];
}

function worstOf(fg: Rgb, surfaces: readonly Rgb[]): { readonly bg: Rgb; readonly ratio: number } {
  let bg = surfaces[0];
  let ratio = contrastRatio(fg, bg);
  for (let i = 1; i < surfaces.length; i += 1) {
    const next = contrastRatio(fg, surfaces[i]);
    if (next < ratio) {
      bg = surfaces[i];
      ratio = next;
    }
  }
  return { bg, ratio };
}

function guardAgainstSurfaces(
  requested: Rgb,
  surfaces: readonly Rgb[],
  min: number,
): { readonly ok: true; readonly color: Rgb; readonly adjusted: boolean } | { readonly ok: false } {
  const initial = worstOf(requested, surfaces);
  if (initial.ratio >= min) {
    return { ok: true, color: requested, adjusted: false };
  }
  const first = ensureContrast(requested, initial.bg, min);
  if (!first.ok) return { ok: false };
  const check = worstOf(first.color, surfaces);
  if (check.ratio >= min) {
    return { ok: true, color: first.color, adjusted: first.adjusted };
  }
  const second = ensureContrast(first.color, check.bg, min);
  if (!second.ok) return { ok: false };
  if (worstOf(second.color, surfaces).ratio < min) return { ok: false };
  return { ok: true, color: second.color, adjusted: true };
}

export interface OverrideGuardResult {
  readonly vars: Readonly<Record<string, string>>;
  readonly notes: readonly AppearanceNote[];
}

function defaultAnsiColor(
  key: AnsiColorKey,
  tokens: Readonly<Record<TokenKey, string>>,
  derivedSyntax: Readonly<Record<SyntaxKey, string>>,
): string {
  switch (key) {
    case "black":
      return formatHex(tripletChannels(tokens["--c-text-faint"]));
    case "brightBlack":
      return formatHex(tripletChannels(tokens["--c-text-muted"]));
    case "red":
    case "brightRed":
      return formatHex(tripletChannels(tokens["--c-danger"]));
    case "green":
    case "brightGreen":
      return formatHex(tripletChannels(tokens["--c-ok"]));
    case "yellow":
    case "brightYellow":
      return formatHex(tripletChannels(tokens["--c-warn"]));
    case "blue":
    case "brightBlue":
      return formatHex(tripletChannels(tokens["--c-info"]));
    case "magenta":
    case "brightMagenta":
      return derivedSyntax["--c-syntax-keyword"];
    case "cyan":
    case "brightCyan":
      return derivedSyntax["--c-syntax-type"];
    case "white":
    case "brightWhite":
      return formatHex(tripletChannels(tokens["--c-text"]));
  }
}

/**
 * Guards custom theme `syntax` and `ansi` hex overrides through `ensureContrast`
 * against the active code and terminal surfaces. Falls back to the guarded
 * derived default when `ensureContrast` refuses a colour, and reports every
 * adjustment or fallback in `notes`.
 */
export function guardAppearanceOverrides(
  customTheme: Pick<GitPulseTheme, "syntax" | "ansi">,
  tokens: Readonly<Record<TokenKey, string>>,
  derivedSyntax: Readonly<Record<SyntaxKey, string>>,
): OverrideGuardResult {
  const vars: Record<string, string> = {};
  const notes: AppearanceNote[] = [];

  const bg = tripletChannels(tokens["--c-bg"]);
  const surface = tripletChannels(tokens["--c-surface"]);
  const surfaceHover = tripletChannels(tokens["--c-surface-hover"]);
  const surfaces: readonly Rgb[] = [bg, surface, surfaceHover];

  if (customTheme.syntax) {
    const tintFills: readonly Rgb[] = [
      tripletChannels(tokens["--c-ok"]),
      tripletChannels(tokens["--c-danger"]),
      tripletChannels(tokens["--c-accent"]),
    ];
    const codeBackgrounds: Rgb[] = [...surfaces];
    for (const surfaceRgb of surfaces) {
      for (const fill of tintFills) {
        codeBackgrounds.push(over(fill, CODE_TINT_ALPHA, surfaceRgb));
      }
    }

    const adjusted: string[] = [];
    const fallbacks: string[] = [];
    for (const key of THEME_SYNTAX_KEYS) {
      const hex = customTheme.syntax[key];
      if (!hex) continue;
      const varName = `--c-syntax-${key}` as SyntaxKey;
      const rgb = parseHex(hex);
      if (!rgb) {
        vars[varName] = derivedSyntax[varName];
        fallbacks.push(key);
        continue;
      }
      const guarded = guardAgainstSurfaces(rgb, codeBackgrounds, TEXT_MIN);
      if (!guarded.ok) {
        vars[varName] = derivedSyntax[varName];
        fallbacks.push(key);
      } else if (guarded.adjusted) {
        vars[varName] = formatHex(guarded.color);
        adjusted.push(key);
      } else {
        vars[varName] = formatHex(rgb);
      }
    }
    if (adjusted.length > 0 || fallbacks.length > 0) {
      const parts: string[] = [];
      if (adjusted.length > 0) parts.push(`adjusted ${adjusted.join(", ")}`);
      if (fallbacks.length > 0) parts.push(`used guarded defaults for ${fallbacks.join(", ")}`);
      notes.push({
        id: "syntax-override-adjusted",
        tone: fallbacks.length > 0 ? "warn" : "info",
        text: `Custom syntax colours were updated to keep 4.5:1 contrast (${parts.join("; ")}).`,
      });
    }
  }

  if (customTheme.ansi) {
    const terminalBackgrounds: readonly Rgb[] = [bg, surface];
    const adjusted: string[] = [];
    const fallbacks: string[] = [];
    for (const key of ANSI_COLOR_KEYS) {
      const hex = customTheme.ansi[key];
      if (!hex) continue;
      const varName = ansiVarName(key);
      const rgb = parseHex(hex);
      if (!rgb) {
        vars[varName] = defaultAnsiColor(key, tokens, derivedSyntax);
        fallbacks.push(key);
        continue;
      }
      const guarded = guardAgainstSurfaces(rgb, terminalBackgrounds, TEXT_MIN);
      if (!guarded.ok) {
        vars[varName] = defaultAnsiColor(key, tokens, derivedSyntax);
        fallbacks.push(key);
      } else if (guarded.adjusted) {
        vars[varName] = formatHex(guarded.color);
        adjusted.push(key);
      } else {
        vars[varName] = formatHex(rgb);
      }
    }
    if (adjusted.length > 0 || fallbacks.length > 0) {
      const parts: string[] = [];
      if (adjusted.length > 0) parts.push(`adjusted ${adjusted.join(", ")}`);
      if (fallbacks.length > 0) parts.push(`used guarded defaults for ${fallbacks.join(", ")}`);
      notes.push({
        id: "ansi-override-adjusted",
        tone: fallbacks.length > 0 ? "warn" : "info",
        text: `Custom terminal ANSI colours were updated to keep 4.5:1 contrast (${parts.join("; ")}).`,
      });
    }
  }

  return { vars, notes };
}

const STATUS_ON_KEY: Readonly<Record<TranslucentStatusKey, TokenKey>> = {
  "--c-ok": "--c-on-ok",
  "--c-warn": "--c-on-warn",
  "--c-danger": "--c-on-danger",
  "--c-info": "--c-on-info",
  "--c-unknown": "--c-on-unknown",
};

export function planAppearance(prefs: AppearancePrefs, context: AppearanceContext): AppearancePlan {
  const vars: Record<string, string> = {};
  const attributes: Record<string, string | null> = {};
  const notes: AppearanceNote[] = [];
  const { theme } = context;
  let accentOverride: string | null = null;

  if (prefs.logoPalette !== DEFAULT_BRAND_LOGO_PALETTE) {
    vars["--brand-gradient"] = brandGradientCss(prefs.logoPalette, theme);
  }

  // Palette and accent. Resolve per-appearance custom theme first, falling back to
  // single-slot `customTheme` and then to the highest-priority enabled Mod theme
  // for this appearance.
  const pairSlot = prefs.customThemeByAppearance?.[theme] ?? null;
  const fallbackSingle = prefs.customTheme;
  const modTheme = [...(context.modThemes ?? [])].reverse().find((t) => t.appearance === theme) ?? null;
  const customTheme =
    pairSlot && pairSlot.appearance === theme
      ? pairSlot
      : fallbackSingle !== null && fallbackSingle.appearance === theme
        ? fallbackSingle
        : modTheme;
  const themeActive = customTheme !== null && customTheme.appearance === theme;
  if (customTheme === null && fallbackSingle !== null && fallbackSingle.appearance !== theme) {
    notes.push({
      id: "theme-other-mode",
      tone: "info",
      text: `“${fallbackSingle.name}” draws in ${fallbackSingle.appearance} mode. This window is ${theme}, so it uses the built-in palette.`,
    });
  }
  const requestedAccent =
    prefs.customAccent !== ""
      ? prefs.customAccent
      : prefs.accent !== DEFAULT_ACCENT
        ? presetHex(prefs.accent, theme)
        : null;
  let themeApplied = false;
  let appliedTokens: Readonly<Record<(typeof TOKEN_KEYS)[number], string>> | null = null;
  if (themeActive && customTheme !== null) {
    const result = deriveTokens(themeInputs(customTheme, requestedAccent ?? customTheme.colors.accent), theme);
    if (result.ok) {
      themeApplied = true;
      appliedTokens = result.tokens;
      for (const key of TOKEN_KEYS) {
        if (key === "--c-accent") accentOverride = result.tokens[key];
        else vars[key] = result.tokens[key];
      }
      // The code colours follow the palette: guarded against its own code background.
      for (const key of SYNTAX_KEYS) vars[key] = result.syntax[key];
      if (customTheme.syntax || customTheme.ansi) {
        const guardedOverrides = guardAppearanceOverrides(customTheme, result.tokens, result.syntax);
        Object.assign(vars, guardedOverrides.vars);
        notes.push(...guardedOverrides.notes);
      }
      const entry = accentEntry(result.report);
      if (entry?.adjusted) {
        notes.push({
          id: "accent-adjusted",
          tone: "info",
          text: `The accent was adjusted to ${entry.ratio.toFixed(1)}:1 so it stays readable on this theme.`,
        });
      }
    } else {
      const detail = result.failures
        .map((failure) =>
          failure.ratio === undefined
            ? `${failure.key} ${failure.message}`
            : `${failure.key} reaches ${failure.ratio.toFixed(1)}:1 of ${failure.minimum}:1`,
        )
        .join("; ");
      notes.push({
        id: "theme-refused",
        tone: "warn",
        text: `“${customTheme.name}” isn't applied. ${detail}.`,
      });
    }
  }
  if (!themeApplied && prefs.customAccent !== "") {
    const outcome = resolveAccent(prefs, theme);
    if (outcome.status === "passes" || outcome.status === "adjusted") {
      const rgb = parseHex(outcome.resolved);
      accentOverride = rgb ? formatTriplet(rgb) : null;
      if (outcome.status === "adjusted") {
        notes.push({
          id: "accent-adjusted",
          tone: "info",
          text: `Adjusted from ${outcome.requested} to ${outcome.resolved} (${outcome.ratio.toFixed(1)}:1) so accent text stays readable.`,
        });
      }
    } else if (outcome.status === "snapped") {
      const rgb = parseHex(outcome.resolved);
      accentOverride = rgb ? formatTriplet(rgb) : null;
      notes.push({
        id: "accent-snapped",
        tone: "warn",
        text: `${outcome.requested} can't reach readable contrast in this theme. Using ${accentFor(outcome.preset).label} instead.`,
      });
    }
  }

  // Type.
  const ui = normalizeFamily(prefs.fontUi);
  if (ui) vars["--gp-font-ui"] = fontStack(ui, DEFAULT_UI_STACK);
  const mono = normalizeFamily(prefs.fontMono);
  if (mono) vars["--gp-font-mono"] = fontStack(mono, DEFAULT_MONO_STACK);

  // Shape and density: plain CSS, no host capability needed.
  attributes["data-density"] = prefs.density;
  const scale = clamp(prefs.radiusScale, RADIUS_SCALE_RANGE.min, RADIUS_SCALE_RANGE.max);
  if (Math.abs(scale - SHIPPED_RADIUS_SCALE) > 1e-6) {
    vars["--gp-radius-scale"] = String(Number(scale.toFixed(3)));
    attributes["data-radius-scale"] = String(Number(scale.toFixed(3)));
  } else {
    attributes["data-radius-scale"] = null;
  }

  // The background field in force, and the material floor measured over it.
  const shipped = SHIPPED_FIELD[theme];
  const fieldTheme = themeApplied && customTheme?.field ? customTheme.field : null;
  const hues = fieldTheme ? fieldTheme.hues.map((hex) => parseHex(hex) ?? shipped.hues[0]) : shipped.hues;
  const share = fieldTheme ? fieldTheme.gain : FIELD_GAIN[prefs.fieldLevel];
  const activePalette =
    appliedTokens === null
      ? shippedPalette(theme)
      : derivedPalette(theme, appliedTokens, {
          blobs: hues.map((hue) => rotateHue(hue as Rgb, prefs.fieldHue)),
          gain: shipped.gain * share,
        });
  // The shipped palette's floor is measured once at load. An applied theme
  // changes the veil, the surfaces and the inks, so its floor is measured over
  // its own derived ladder: a theme is never held to a floor computed for a
  // palette it does not draw.
  let materialFloor =
    appliedTokens === null ? MATERIAL_FLOOR[theme] : measureFloor(theme, activePalette).floor;

  // Material, float blur, background field: the `html.macos` tokens.
  attributes["data-float-blur"] = null;
  attributes["data-backdrop"] = null;
  attributes["data-backdrop-dim"] = null;
  if (context.nativeMaterial) {
    const activeRoles = derivedTranslucentRoles(theme, vars);
    const opaqueSurfaces: readonly Rgb[] = [
      activePalette.stack.fillBg.color,
      activePalette.stack.surface.color,
      activePalette.stack.hover.color,
    ];
    const WHITE: Rgb = [255, 255, 255];
    const darkInk = oklchToRgb({ l: 0.1, c: 0.01, h: rgbToOklch(activePalette.shell).h });

    // Lift faint, status, and syntax token lightness at intensity `t` before
    // raising `materialFloor`, so translucent windows keep thinner glass while
    // every role holds 4.5:1 across all desktops, hue blobs, and opaque surfaces.
    const adaptRolesAt = (
      t: number,
    ): { readonly ok: true; readonly lifts: Readonly<Record<string, string>> } | { readonly ok: false } => {
      const groundColors: Rgb[] = [
        ...grounds(theme, t, activePalette).map((entry) => entry.color),
        ...opaqueSurfaces,
      ];
      const lifts: Record<string, string> = {};

      const faintResult = guardAgainstSurfaces(activeRoles.faint, groundColors, TEXT_MIN);
      if (!faintResult.ok) return { ok: false };
      if (faintResult.adjusted) lifts["--c-text-faint"] = formatTriplet(faintResult.color);

      for (const key of TRANSLUCENT_STATUS_KEYS) {
        const statusResult = guardAgainstSurfaces(activeRoles.status[key], groundColors, TEXT_MIN);
        if (!statusResult.ok) return { ok: false };
        if (statusResult.adjusted) {
          lifts[key] = formatTriplet(statusResult.color);
          const onKey = STATUS_ON_KEY[key];
          const onInk = contrastRatio(WHITE, statusResult.color) >= TEXT_MIN ? WHITE : darkInk;
          if (contrastRatio(onInk, statusResult.color) >= TEXT_MIN) {
            lifts[onKey] = formatTriplet(onInk);
          }
        }
      }

      for (const key of SYNTAX_KEYS) {
        const syntaxResult = guardAgainstSurfaces(activeRoles.syntax[key], groundColors, TEXT_MIN);
        if (!syntaxResult.ok) return { ok: false };
        if (syntaxResult.adjusted) lifts[key] = `rgb(${formatTriplet(syntaxResult.color)})`;
      }

      return { ok: true, lifts };
    };

    while (materialFloor < 1 && !adaptRolesAt(materialFloor).ok) {
      materialFloor = Math.round((materialFloor + INTENSITY_STEP) * 100) / 100;
    }

    const floor = materialFloor;
    const wanted = prefs.materialIntensity[theme];
    const intensity = clamp(wanted, floor, 1);
    const adapted = adaptRolesAt(intensity);
    if (adapted.ok) {
      Object.assign(vars, adapted.lifts);
    }
    if (intensity > 0) vars["--gp-material"] = String(Number(intensity.toFixed(3)));
    if (wanted < floor) {
      notes.push({
        id: "material-floor",
        tone: "info",
        text: `Held at ${Math.round(floor * 100)}% in ${theme} mode: thinner glass would put text under 4.5:1 over some desktops.`,
      });
    }

    const blur = Math.round(clamp(prefs.floatBlur, 0, FLOAT_BLUR_MAX));
    if (blur === 0) attributes["data-float-blur"] = "off";
    else if (blur !== FLOAT_BLUR_SHIPPED) vars["--gp-float-blur"] = `${blur}px`;

    if (share !== 1) vars["--mac-hue-gain"] = String(Number((shipped.gain * share).toFixed(3)));
    if (fieldTheme || prefs.fieldHue !== 0) {
      const names = ["--mac-hue-a", "--mac-hue-b", "--mac-hue-c", "--mac-hue-d"];
      hues.forEach((hue, index) => {
        vars[names[index]] = formatTriplet(rotateHue(hue as Rgb, prefs.fieldHue));
      });
    }

    // Wallpaper. Painted beneath the shell veil (app.css), where the material
    // model's white/black-desktop proof already covers any picture.
    const url = backdropUrl(prefs.backdrop, context.customBackdrop);
    const css = url === null ? null : backdropCssValue(url);
    if (css !== null) {
      vars["--gp-backdrop"] = css;
      attributes["data-backdrop"] = prefs.backdrop;
      // Fades the picture, still or moving, toward the ground colour by the
      // same amount, so a gate flip between the two never changes brightness.
      const dim = backdropDim(prefs.wallpaperIntensity);
      if (dim > 0) {
        vars["--gp-backdrop-dim"] = String(dim);
        attributes["data-backdrop-dim"] = "";
      }
      if (prefs.reduceTransparency) {
        notes.push({
          id: "backdrop-hidden",
          tone: "info",
          text: "Transparency is reduced, so surfaces are solid and the wallpaper is hidden.",
        });
      } else if (intensity >= 0.95) {
        notes.push({
          id: "backdrop-hidden",
          tone: "info",
          text: `Material intensity is ${Math.round(intensity * 100)}%, which covers the wallpaper. Lower it to let the picture through.`,
        });
      }
    } else if (prefs.backdrop === "custom") {
      const status = context.customBackdrop?.status ?? "loading";
      if (status !== "loading") {
        notes.push({
          id: "backdrop-missing",
          tone: "warn",
          text:
            status === "unavailable"
              ? "Your wallpaper image couldn't be read from this window's storage, so none is drawn."
              : "Your wallpaper image is no longer stored, so none is drawn. Choose an image again.",
        });
      }
    }
  } else if (prefs.backdrop !== "none") {
    notes.push({
      id: "backdrop-host",
      tone: "info",
      text: "Wallpapers draw behind the translucent window material, which this computer's window doesn't use.",
    });
  }

  return {
    vars,
    attributes,
    accentOverride,
    transparencyReduced: context.nativeMaterial && prefs.reduceTransparency,
    materialFloor,
    notes,
  };
}

/** The fade a wallpaper intensity asks for: 0 at full strength, never negative or above 0.9. */
export function backdropDim(intensity: number): number {
  const held = clamp(finite(intensity, 1), WALLPAPER_INTENSITY_RANGE.min, WALLPAPER_INTENSITY_RANGE.max);
  return Number((1 - held).toFixed(3));
}

/** The URL a wallpaper choice draws, or null when there is nothing to draw (yet). */
export function backdropUrl(backdrop: BackdropId, custom: CustomBackdrop | undefined): string | null {
  if (isBuiltinBackdrop(backdrop)) return builtinBackdropUrl(backdrop);
  if (backdrop === "custom" && custom?.status === "ready") return custom.url;
  return null;
}

// --- DOM --------------------------------------------------------------------

export interface AppearanceTarget {
  readonly style: {
    setProperty(name: string, value: string): void;
    removeProperty(name: string): void;
  };
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
}

/** Writes `plan` and clears every managed property it no longer sets. */
export function writeAppearance(plan: AppearancePlan, target: AppearanceTarget): void {
  for (const name of MANAGED_VARS) {
    const value = plan.vars[name];
    if (value === undefined) target.style.removeProperty(name);
    else target.style.setProperty(name, value);
  }
  for (const name of MANAGED_ATTRIBUTES) {
    const value = plan.attributes[name];
    if (value === undefined || value === null) target.removeAttribute(name);
    else target.setAttribute(name, value);
  }
}

const noteStore = writable<readonly AppearanceNote[]>([]);
/** The notices the last plan owed the reader (a guard adjustment, a refused theme). */
export const appearanceNotes: Readable<readonly AppearanceNote[]> = { subscribe: noteStore.subscribe };

const floorStore = writable<number>(0);
/** The material floor the last plan measured, for the intensity slider's minimum. */
export const appearanceMaterialFloor: Readable<number> = { subscribe: floorStore.subscribe };

const NO_CUSTOM_BACKDROP: Readable<CustomBackdrop> = { subscribe: (run) => (run({ status: "none" }), () => {}) };

export interface AppearanceSources {
  readonly prefs: Readable<AppearancePrefs>;
  readonly theme: Readable<Appearance>;
  readonly platform: Readable<{ readonly native_material: boolean }>;
  /** The reader's own wallpaper image; omitted where there is none to read. */
  readonly customBackdrop?: Readable<CustomBackdrop>;
  readonly target?: AppearanceTarget | null;
}

/**
 * Keeps the document in step with the stores. Returns the unsubscribe. Outside a
 * document (SSR, a unit test with no DOM) it does nothing and says so by
 * returning a no-op.
 */
export function installAppearance(sources: AppearanceSources): () => void {
  const target = sources.target ?? (typeof document === "undefined" ? null : document.documentElement);
  if (!target) return () => {};
  const combined = derived(
    [sources.prefs, sources.theme, sources.platform, sources.customBackdrop ?? NO_CUSTOM_BACKDROP],
    ([prefs, theme, platform, customBackdrop]) => ({
      prefs,
      theme,
      nativeMaterial: platform.native_material,
      customBackdrop,
    }),
  );
  return combined.subscribe(({ prefs, theme, nativeMaterial, customBackdrop }) => {
    const plan = planAppearance(prefs, { theme, nativeMaterial, customBackdrop });
    floorStore.set(plan.materialFloor);
    // Order matters: the override first, so the `applyAccent` below (and the one
    // App.svelte runs on every accent change) writes the same value.
    setAccentOverride(plan.accentOverride);
    writeAppearance(plan, target);
    applyAccent(prefs.accent, theme, target);
    setUserTransparencyReduced(plan.transparencyReduced);
    noteStore.set(plan.notes);
  });
}

