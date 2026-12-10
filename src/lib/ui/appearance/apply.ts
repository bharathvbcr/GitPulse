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
  SHIPPED_BASE_HEX,
  SHIPPED_CONTRAST,
  SYNTAX_KEYS,
  TOKEN_KEYS,
  deriveTokens,
  type Appearance,
  type DeriveInputs,
  type GuardReportEntry,
} from "../color/derive";
import {
  clampToGamut,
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
import { derivedPalette, measureFloor } from "./materialModel";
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

/** Palette, syntax, ANSI and brand-gradient inline properties. */
export const PALETTE_VARS: readonly string[] = [
  ...TOKEN_KEYS.filter((key) => key !== "--c-accent"),
  ...SYNTAX_KEYS,
  ...ANSI_COLOR_KEYS.map(ansiVarName),
  "--brand-gradient",
];
export const PALETTE_ATTRIBUTES: readonly string[] = [];

/** Typography and shape inline properties and attributes. */
export const TYPOGRAPHY_VARS: readonly string[] = [
  "--gp-font-ui",
  "--gp-font-mono",
  "--gp-radius-scale",
];
export const TYPOGRAPHY_ATTRIBUTES: readonly string[] = [
  "data-density",
  "data-radius-scale",
];

/** Glass material, float blur and background field inline properties and attributes. */
export const MATERIAL_VARS: readonly string[] = [
  "--gp-material",
  "--gp-float-blur",
  "--mac-hue-a",
  "--mac-hue-b",
  "--mac-hue-c",
  "--mac-hue-d",
  "--mac-hue-gain",
];
export const MATERIAL_ATTRIBUTES: readonly string[] = [
  "data-float-blur",
];

/** Wallpaper backdrop inline properties and attributes. */
export const BACKDROP_VARS: readonly string[] = [
  "--gp-backdrop",
  "--gp-backdrop-dim",
];
export const BACKDROP_ATTRIBUTES: readonly string[] = [
  "data-backdrop",
  "data-backdrop-dim",
];

/** Every inline property this module may set, so a plan can clear what it no longer sets. */
export const MANAGED_VARS: readonly string[] = [
  ...PALETTE_VARS,
  ...TYPOGRAPHY_VARS,
  ...MATERIAL_VARS,
  ...BACKDROP_VARS,
];

export const MANAGED_ATTRIBUTES: readonly string[] = [
  ...PALETTE_ATTRIBUTES,
  ...TYPOGRAPHY_ATTRIBUTES,
  ...MATERIAL_ATTRIBUTES,
  ...BACKDROP_ATTRIBUTES,
];

export type AppearanceDomain = "palette" | "typography" | "material" | "backdrop";

export interface AppearanceMetrics {
  readonly propertyWrites: number;
  readonly propertyRemovals: number;
  readonly attributeWrites: number;
  readonly attributeRemovals: number;
  readonly domainRuns: Readonly<Record<AppearanceDomain, number>>;
  readonly measureFloorCalls: number;
  readonly planCalls: number;
  readonly lastPlanMs: number;
  readonly maxPlanMs: number;
  readonly totalPlanMs: number;
}

const metrics = {
  propertyWrites: 0,
  propertyRemovals: 0,
  attributeWrites: 0,
  attributeRemovals: 0,
  domainRuns: {
    palette: 0,
    typography: 0,
    material: 0,
    backdrop: 0,
  },
  measureFloorCalls: 0,
  planCalls: 0,
  lastPlanMs: 0,
  maxPlanMs: 0,
  totalPlanMs: 0,
};

/** Returns a snapshot of root CSS write and planning counters for debug/test budgets. */
export function getAppearanceMetrics(): AppearanceMetrics {
  return {
    propertyWrites: metrics.propertyWrites,
    propertyRemovals: metrics.propertyRemovals,
    attributeWrites: metrics.attributeWrites,
    attributeRemovals: metrics.attributeRemovals,
    domainRuns: { ...metrics.domainRuns },
    measureFloorCalls: metrics.measureFloorCalls,
    planCalls: metrics.planCalls,
    lastPlanMs: metrics.lastPlanMs,
    maxPlanMs: metrics.maxPlanMs,
    totalPlanMs: metrics.totalPlanMs,
  };
}

/** Resets debug-mode appearance DOM write and planning counters. */
export function resetAppearanceMetrics(): void {
  metrics.propertyWrites = 0;
  metrics.propertyRemovals = 0;
  metrics.attributeWrites = 0;
  metrics.attributeRemovals = 0;
  metrics.domainRuns.palette = 0;
  metrics.domainRuns.typography = 0;
  metrics.domainRuns.material = 0;
  metrics.domainRuns.backdrop = 0;
  metrics.measureFloorCalls = 0;
  metrics.planCalls = 0;
  metrics.lastPlanMs = 0;
  metrics.maxPlanMs = 0;
  metrics.totalPlanMs = 0;
}

function nowMs(): number {
  return typeof performance !== "undefined" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();
}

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

// --- domain planners --------------------------------------------------------

export type PaletteSlice = Pick<
  AppearancePrefs,
  "accent" | "customAccent" | "customTheme" | "customThemeByAppearance" | "logoPalette"
>;

export interface PaletteContext {
  readonly theme: Appearance;
  readonly modThemes?: readonly GitPulseTheme[];
}

export interface PalettePlan {
  readonly vars: Readonly<Record<string, string>>;
  readonly accentOverride: string | null;
  readonly appliedTokens: Readonly<Record<(typeof TOKEN_KEYS)[number], string>> | null;
  readonly fieldTheme: NonNullable<GitPulseTheme["field"]> | null;
  readonly notes: readonly AppearanceNote[];
}

export function planPalette(prefs: PaletteSlice, context: PaletteContext): PalettePlan {
  const vars: Record<string, string> = {};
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
      if (customTheme.syntax) {
        for (const key of THEME_SYNTAX_KEYS) {
          const hex = customTheme.syntax[key];
          if (hex) vars[`--c-syntax-${key}`] = hex;
        }
      }
      if (customTheme.ansi) {
        for (const key of ANSI_COLOR_KEYS) {
          const hex = customTheme.ansi[key];
          if (hex) vars[ansiVarName(key)] = hex;
        }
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

  return {
    vars,
    accentOverride,
    appliedTokens,
    fieldTheme: themeApplied && customTheme?.field ? customTheme.field : null,
    notes,
  };
}

export type TypographySlice = Pick<AppearancePrefs, "fontUi" | "fontMono" | "density" | "radiusScale">;

export interface TypographyPlan {
  readonly vars: Readonly<Record<string, string>>;
  readonly attributes: Readonly<Record<string, string | null>>;
}

export function planTypography(prefs: TypographySlice): TypographyPlan {
  const vars: Record<string, string> = {};
  const attributes: Record<string, string | null> = {};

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

  return { vars, attributes };
}

export type MaterialSlice = Pick<
  AppearancePrefs,
  "materialIntensity" | "floatBlur" | "fieldLevel" | "fieldHue" | "reduceTransparency"
>;

export interface MaterialContext {
  readonly theme: Appearance;
  readonly nativeMaterial: boolean;
  readonly appliedTokens: Readonly<Record<(typeof TOKEN_KEYS)[number], string>> | null;
  readonly fieldTheme: NonNullable<GitPulseTheme["field"]> | null;
}

export interface MaterialPlan {
  readonly vars: Readonly<Record<string, string>>;
  readonly attributes: Readonly<Record<string, string | null>>;
  readonly transparencyReduced: boolean;
  readonly materialFloor: number;
  readonly resolvedIntensity: number;
  readonly notes: readonly AppearanceNote[];
}

const floorCache = new Map<string, number>();
const FLOOR_CACHE_MAX = 32;

function cachedCustomFloor(
  theme: Appearance,
  appliedTokens: Readonly<Record<(typeof TOKEN_KEYS)[number], string>>,
  hues: readonly Rgb[],
  gain: number,
  fieldHue: number,
): number {
  const key = [
    theme,
    appliedTokens["--c-bg"],
    appliedTokens["--c-surface"],
    appliedTokens["--c-surface-hover"],
    appliedTokens["--c-text"],
    appliedTokens["--c-text-muted"],
    hues.map((rgb) => rgb.join(",")).join(";"),
    gain.toFixed(4),
    fieldHue,
  ].join("|");
  const hit = floorCache.get(key);
  if (hit !== undefined) return hit;
  metrics.measureFloorCalls += 1;
  const floor = measureFloor(
    theme,
    derivedPalette(theme, appliedTokens, {
      blobs: hues.map((hue) => rotateHue(hue, fieldHue)),
      gain,
    }),
  ).floor;
  if (floorCache.size >= FLOOR_CACHE_MAX) {
    const oldest = floorCache.keys().next().value;
    if (oldest !== undefined) floorCache.delete(oldest);
  }
  floorCache.set(key, floor);
  return floor;
}

export function planMaterial(prefs: MaterialSlice, context: MaterialContext): MaterialPlan {
  const vars: Record<string, string> = {};
  const attributes: Record<string, string | null> = { "data-float-blur": null };
  const notes: AppearanceNote[] = [];
  const { theme, nativeMaterial, appliedTokens, fieldTheme } = context;

  // The background field in force, and the material floor measured over it.
  const shipped = SHIPPED_FIELD[theme];
  const hues: readonly Rgb[] = fieldTheme
    ? fieldTheme.hues.map((hex) => parseHex(hex) ?? shipped.hues[0])
    : shipped.hues;
  const share = fieldTheme ? fieldTheme.gain : FIELD_GAIN[prefs.fieldLevel];
  // The shipped palette's floor is measured once at load. An applied theme
  // changes the veil, the surfaces and the inks, so its floor is measured over
  // its own derived ladder and memoized by palette + field inputs.
  const materialFloor =
    appliedTokens === null
      ? MATERIAL_FLOOR[theme]
      : cachedCustomFloor(theme, appliedTokens, hues, shipped.gain * share, prefs.fieldHue);

  let resolvedIntensity = 0;
  if (nativeMaterial) {
    const floor = materialFloor;
    const wanted = prefs.materialIntensity[theme];
    const intensity = clamp(wanted, floor, 1);
    resolvedIntensity = intensity;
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
        vars[names[index]] = formatTriplet(rotateHue(hue, prefs.fieldHue));
      });
    }
  }

  return {
    vars,
    attributes,
    transparencyReduced: nativeMaterial && prefs.reduceTransparency,
    materialFloor,
    resolvedIntensity,
    notes,
  };
}

export type BackdropSlice = Pick<AppearancePrefs, "backdrop" | "wallpaperIntensity" | "reduceTransparency">;

export interface BackdropContext {
  readonly nativeMaterial: boolean;
  readonly customBackdrop?: CustomBackdrop;
  /** Whether the resolved material intensity is high enough (>= 0.95) to cover the wallpaper. */
  readonly opaqueMaterial: boolean;
  readonly resolvedIntensity: number;
}

export interface BackdropPlan {
  readonly vars: Readonly<Record<string, string>>;
  readonly attributes: Readonly<Record<string, string | null>>;
  readonly notes: readonly AppearanceNote[];
}

export function planBackdrop(prefs: BackdropSlice, context: BackdropContext): BackdropPlan {
  const vars: Record<string, string> = {};
  const attributes: Record<string, string | null> = {
    "data-backdrop": null,
    "data-backdrop-dim": null,
  };
  const notes: AppearanceNote[] = [];

  if (context.nativeMaterial) {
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
      } else if (context.opaqueMaterial) {
        notes.push({
          id: "backdrop-hidden",
          tone: "info",
          text: `Material intensity is ${Math.round(context.resolvedIntensity * 100)}%, which covers the wallpaper. Lower it to let the picture through.`,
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

  return { vars, attributes, notes };
}

export function planAppearance(prefs: AppearancePrefs, context: AppearanceContext): AppearancePlan {
  const start = nowMs();
  const palette = planPalette(prefs, { theme: context.theme, modThemes: context.modThemes });
  const typography = planTypography(prefs);
  const material = planMaterial(prefs, {
    theme: context.theme,
    nativeMaterial: context.nativeMaterial,
    appliedTokens: palette.appliedTokens,
    fieldTheme: palette.fieldTheme,
  });
  const backdrop = planBackdrop(prefs, {
    nativeMaterial: context.nativeMaterial,
    customBackdrop: context.customBackdrop,
    opaqueMaterial: material.resolvedIntensity >= 0.95,
    resolvedIntensity: material.resolvedIntensity,
  });

  const elapsed = Math.max(0, nowMs() - start);
  metrics.planCalls += 1;
  metrics.lastPlanMs = elapsed;
  metrics.maxPlanMs = Math.max(metrics.maxPlanMs, elapsed);
  metrics.totalPlanMs += elapsed;

  return {
    vars: { ...palette.vars, ...typography.vars, ...material.vars, ...backdrop.vars },
    attributes: { ...typography.attributes, ...material.attributes, ...backdrop.attributes },
    accentOverride: palette.accentOverride,
    transparencyReduced: material.transparencyReduced,
    materialFloor: material.materialFloor,
    notes: [...palette.notes, ...material.notes, ...backdrop.notes],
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

export interface DiffedDomainWriter {
  write(vars: Readonly<Record<string, string>>, attributes?: Readonly<Record<string, string | null>>): number;
}

/**
 * Diffed writer for one CSS domain: tracks the last written values and calls
 * `setProperty` / `removeProperty` / `setAttribute` / `removeAttribute` only
 * for entries that actually changed.
 */
export function createDiffedWriter(
  managedVars: readonly string[],
  managedAttributes: readonly string[],
  target: AppearanceTarget,
): DiffedDomainWriter {
  const prevVars = new Map<string, string>();
  const prevAttrs = new Map<string, string>();
  return {
    write(vars, attributes = {}) {
      let writes = 0;
      for (const name of managedVars) {
        const next = vars[name];
        const prev = prevVars.get(name);
        if (next === prev) continue;
        if (next === undefined) {
          target.style.removeProperty(name);
          prevVars.delete(name);
          metrics.propertyRemovals += 1;
        } else {
          target.style.setProperty(name, next);
          prevVars.set(name, next);
          metrics.propertyWrites += 1;
        }
        writes += 1;
      }
      for (const name of managedAttributes) {
        const raw = attributes[name];
        const next = raw === null || raw === undefined ? undefined : raw;
        const prev = prevAttrs.get(name);
        if (next === prev) continue;
        if (next === undefined) {
          target.removeAttribute(name);
          prevAttrs.delete(name);
          metrics.attributeRemovals += 1;
        } else {
          target.setAttribute(name, next);
          prevAttrs.set(name, next);
          metrics.attributeWrites += 1;
        }
        writes += 1;
      }
      return writes;
    },
  };
}

/** Writes `plan` and clears every managed property it no longer sets. */
export function writeAppearance(plan: AppearancePlan, target: AppearanceTarget): void {
  for (const name of MANAGED_VARS) {
    const value = plan.vars[name];
    if (value === undefined) {
      target.style.removeProperty(name);
      metrics.propertyRemovals += 1;
    } else {
      target.style.setProperty(name, value);
      metrics.propertyWrites += 1;
    }
  }
  for (const name of MANAGED_ATTRIBUTES) {
    const value = plan.attributes[name];
    if (value === undefined || value === null) {
      target.removeAttribute(name);
      metrics.attributeRemovals += 1;
    } else {
      target.setAttribute(name, value);
      metrics.attributeWrites += 1;
    }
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

function shallowEqualRecord<T extends Record<string, unknown>>(a: T, b: T): boolean {
  const keys = Object.keys(a) as (keyof T)[];
  for (const key of keys) {
    if (!Object.is(a[key], b[key])) return false;
  }
  return true;
}

function derivedDistinct<S extends [Readable<unknown>, ...Readable<unknown>[]], T extends Record<string, unknown>>(
  stores: S,
  project: (values: { [K in keyof S]: S[K] extends Readable<infer V> ? V : never }) => T,
): Readable<T> {
  let hasPrev = false;
  let prev!: T;
  return derived(stores, (values, set) => {
    const next = project(values as { [K in keyof S]: S[K] extends Readable<infer V> ? V : never });
    if (!hasPrev || !shallowEqualRecord(prev, next)) {
      hasPrev = true;
      prev = next;
      set(next);
    }
  });
}

/**
 * Keeps the document in step with the stores using four independent CSS domain
 * subscriptions (palette, typography, material, backdrop), each backed by a
 * structurally-equal derived slice and a diffed writer.
 *
 * Non-appearance preference updates in `interfaceStore` change none of the
 * slices and trigger zero domain planners or DOM writes. Dragging a single
 * slider (e.g. `floatBlur`) runs only its owning domain planner and writes
 * only the single changed CSS custom property.
 *
 * Returns the unsubscribe. Outside a document (SSR, a unit test with no DOM)
 * it does nothing and returns a no-op.
 */
export function installAppearance(sources: AppearanceSources): () => void {
  const target = sources.target ?? (typeof document === "undefined" ? null : document.documentElement);
  if (!target) return () => {};

  const customBackdropStore = sources.customBackdrop ?? NO_CUSTOM_BACKDROP;

  const paletteWriter = createDiffedWriter(PALETTE_VARS, PALETTE_ATTRIBUTES, target);
  const typographyWriter = createDiffedWriter(TYPOGRAPHY_VARS, TYPOGRAPHY_ATTRIBUTES, target);
  const materialWriter = createDiffedWriter(MATERIAL_VARS, MATERIAL_ATTRIBUTES, target);
  const backdropWriter = createDiffedWriter(BACKDROP_VARS, BACKDROP_ATTRIBUTES, target);

  let paletteNotes: readonly AppearanceNote[] = [];
  let materialNotes: readonly AppearanceNote[] = [];
  let backdropNotes: readonly AppearanceNote[] = [];
  const syncNotes = () => {
    noteStore.set([...paletteNotes, ...materialNotes, ...backdropNotes]);
  };

  // Shared derived state from palette -> material (tokens & custom field) and
  // material -> backdrop (opaque material note threshold).
  const paletteOutputs = writable<{
    readonly appliedTokens: Readonly<Record<(typeof TOKEN_KEYS)[number], string>> | null;
    readonly fieldTheme: NonNullable<GitPulseTheme["field"]> | null;
  }>({ appliedTokens: null, fieldTheme: null });

  const materialOutputs = writable<{
    readonly opaqueMaterial: boolean;
    readonly resolvedIntensity: number;
  }>({ opaqueMaterial: false, resolvedIntensity: 0 });

  const paletteSlice = derivedDistinct([sources.prefs, sources.theme], ([prefs, theme]) => ({
    theme,
    accent: prefs.accent,
    customAccent: prefs.customAccent,
    customTheme: prefs.customTheme,
    customThemeForAppearance: prefs.customThemeByAppearance?.[theme] ?? null,
    logoPalette: prefs.logoPalette,
  }));

  const typographySlice = derivedDistinct([sources.prefs], ([prefs]) => ({
    fontUi: prefs.fontUi,
    fontMono: prefs.fontMono,
    density: prefs.density,
    radiusScale: prefs.radiusScale,
  }));

  const materialSlice = derivedDistinct(
    [sources.prefs, sources.theme, sources.platform, paletteOutputs],
    ([prefs, theme, platform, pal]) => ({
      theme,
      nativeMaterial: platform.native_material,
      intensityForTheme: prefs.materialIntensity[theme],
      floatBlur: prefs.floatBlur,
      fieldLevel: prefs.fieldLevel,
      fieldHue: prefs.fieldHue,
      reduceTransparency: prefs.reduceTransparency,
      appliedTokens: pal.appliedTokens,
      fieldTheme: pal.fieldTheme,
    }),
  );

  const backdropSlice = derivedDistinct(
    [sources.prefs, sources.platform, customBackdropStore, materialOutputs],
    ([prefs, platform, customBackdrop, mat]) => ({
      nativeMaterial: platform.native_material,
      backdrop: prefs.backdrop,
      wallpaperIntensity: prefs.wallpaperIntensity,
      reduceTransparency: prefs.reduceTransparency,
      customStatus: customBackdrop.status,
      customUrl: customBackdrop.status === "ready" ? customBackdrop.url : null,
      opaqueMaterial: mat.opaqueMaterial,
      resolvedIntensity: mat.opaqueMaterial ? mat.resolvedIntensity : 0,
    }),
  );

  let prevPaletteTokens: Readonly<Record<(typeof TOKEN_KEYS)[number], string>> | null = null;
  let prevFieldTheme: NonNullable<GitPulseTheme["field"]> | null = null;
  let prevOpaqueMaterial = false;
  let prevOpaqueIntensity = 0;

  const stopPalette = paletteSlice.subscribe((slice) => {
    const start = nowMs();
    metrics.domainRuns.palette += 1;
    const plan = planPalette(
      {
        accent: slice.accent,
        customAccent: slice.customAccent,
        customTheme: slice.customTheme,
        customThemeByAppearance:
          slice.customThemeForAppearance !== null
            ? {
                dark: slice.theme === "dark" ? slice.customThemeForAppearance : null,
                light: slice.theme === "light" ? slice.customThemeForAppearance : null,
              }
            : undefined,
        logoPalette: slice.logoPalette,
      },
      { theme: slice.theme },
    );
    const elapsed = Math.max(0, nowMs() - start);
    metrics.planCalls += 1;
    metrics.lastPlanMs = elapsed;
    metrics.maxPlanMs = Math.max(metrics.maxPlanMs, elapsed);
    metrics.totalPlanMs += elapsed;

    // Order matters: the override first, so the `applyAccent` below (and the one
    // App.svelte runs on every accent change) writes the same value.
    setAccentOverride(plan.accentOverride);
    paletteWriter.write(plan.vars);
    applyAccent(slice.accent, slice.theme, target);
    paletteNotes = plan.notes;
    syncNotes();

    if (plan.appliedTokens !== prevPaletteTokens || plan.fieldTheme !== prevFieldTheme) {
      prevPaletteTokens = plan.appliedTokens;
      prevFieldTheme = plan.fieldTheme;
      paletteOutputs.set({ appliedTokens: plan.appliedTokens, fieldTheme: plan.fieldTheme });
    }
  });

  const stopTypography = typographySlice.subscribe((slice) => {
    const start = nowMs();
    metrics.domainRuns.typography += 1;
    const plan = planTypography(slice);
    const elapsed = Math.max(0, nowMs() - start);
    metrics.planCalls += 1;
    metrics.lastPlanMs = elapsed;
    metrics.maxPlanMs = Math.max(metrics.maxPlanMs, elapsed);
    metrics.totalPlanMs += elapsed;

    typographyWriter.write(plan.vars, plan.attributes);
  });

  const stopMaterial = materialSlice.subscribe((slice) => {
    const start = nowMs();
    metrics.domainRuns.material += 1;
    const plan = planMaterial(
      {
        materialIntensity: {
          dark: slice.theme === "dark" ? slice.intensityForTheme : 0,
          light: slice.theme === "light" ? slice.intensityForTheme : 0,
        },
        floatBlur: slice.floatBlur,
        fieldLevel: slice.fieldLevel,
        fieldHue: slice.fieldHue,
        reduceTransparency: slice.reduceTransparency,
      },
      {
        theme: slice.theme,
        nativeMaterial: slice.nativeMaterial,
        appliedTokens: slice.appliedTokens,
        fieldTheme: slice.fieldTheme,
      },
    );
    const elapsed = Math.max(0, nowMs() - start);
    metrics.planCalls += 1;
    metrics.lastPlanMs = elapsed;
    metrics.maxPlanMs = Math.max(metrics.maxPlanMs, elapsed);
    metrics.totalPlanMs += elapsed;

    floorStore.set(plan.materialFloor);
    materialWriter.write(plan.vars, plan.attributes);
    setUserTransparencyReduced(plan.transparencyReduced);
    materialNotes = plan.notes;
    syncNotes();

    const opaque = plan.resolvedIntensity >= 0.95;
    const opaqueIntensity = opaque ? plan.resolvedIntensity : 0;
    if (opaque !== prevOpaqueMaterial || opaqueIntensity !== prevOpaqueIntensity) {
      prevOpaqueMaterial = opaque;
      prevOpaqueIntensity = opaqueIntensity;
      materialOutputs.set({ opaqueMaterial: opaque, resolvedIntensity: opaqueIntensity });
    }
  });

  const stopBackdrop = backdropSlice.subscribe((slice) => {
    const start = nowMs();
    metrics.domainRuns.backdrop += 1;
    const customBackdrop: CustomBackdrop =
      slice.customStatus === "ready" && slice.customUrl !== null
        ? { status: "ready", url: slice.customUrl }
        : { status: slice.customStatus === "ready" ? "none" : slice.customStatus };
    const plan = planBackdrop(
      {
        backdrop: slice.backdrop,
        wallpaperIntensity: slice.wallpaperIntensity,
        reduceTransparency: slice.reduceTransparency,
      },
      {
        nativeMaterial: slice.nativeMaterial,
        customBackdrop,
        opaqueMaterial: slice.opaqueMaterial,
        resolvedIntensity: slice.resolvedIntensity,
      },
    );
    const elapsed = Math.max(0, nowMs() - start);
    metrics.planCalls += 1;
    metrics.lastPlanMs = elapsed;
    metrics.maxPlanMs = Math.max(metrics.maxPlanMs, elapsed);
    metrics.totalPlanMs += elapsed;

    backdropWriter.write(plan.vars, plan.attributes);
    backdropNotes = plan.notes;
    syncNotes();
  });

  return () => {
    stopBackdrop();
    stopMaterial();
    stopTypography();
    stopPalette();
  };
}

